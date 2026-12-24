//! The HTTP interface.

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use echo_shared::api::*;
use echo_shared::{is_hash, is_under};
use futures_util::StreamExt as _;
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;

use crate::sources::{Account, CurseForge, Upstream};
use crate::store::{Store, StoreError, StoredEvent, hex, random_token};

const MAX_PACK_FILES: usize = 10_000;
const MAX_JSON: usize = 8 << 20;
const CHALLENGE_LIFE: Duration = Duration::from_secs(120);
/// Where files published on Modrinth or CurseForge are found.
const PLATFORM_FOLDERS: [&str; 3] = ["mods", "resourcepacks", "shaderpacks"];

pub struct Config {
    pub public_url: String,
    /// The header in which our proxy gives the visitor's address. Only safe behind that proxy.
    pub address_header: Option<HeaderName>,
    pub event_quota: u64,
}

struct App {
    store: Store,
    upstream: Upstream,
    config: Config,
    challenges: Mutex<HashMap<String, Instant>>,
    lookups: Limiter,
    logins: Limiter,
}

type Shared = State<Arc<App>>;
type Reply<T> = Result<T, Refusal>;

pub fn router(store: Store, upstream: Upstream, config: Config) -> Router {
    let app = App {
        store,
        upstream,
        config,
        challenges: Mutex::default(),
        lookups: Limiter::new(30),
        logins: Limiter::new(10),
    };
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/api/auth/challenge", post(challenge))
        .route("/api/auth/login", post(login))
        .route("/api/events", get(my_events).post(create_event))
        .route("/api/events/{code}", get(look_up).put(update_info))
        .route("/api/events/{code}/installed", post(count_install))
        .route("/api/events/{code}/disabled", put(disable).delete(enable))
        .route("/api/events/{code}/publish", post(publish).layer(DefaultBodyLimit::max(MAX_JSON)))
        .route("/api/events/{code}/restore/{version}", post(restore))
        .route("/api/events/{code}/organisers/{name}", put(add_organiser).merge(delete(remove_organiser)))
        .route("/api/events/{code}/files/{sha256}", put(upload))
        .route("/files/{sha256}", get(download))
        .route("/files/curseforge/{sha1}", get(download_curseforge))
        .with_state(Arc::new(app))
}

// --- Signing in

async fn challenge(State(app): Shared, Visitor(visitor): Visitor) -> Reply<Json<Challenge>> {
    app.logins.check(visitor)?;
    let server_id = random_token();
    let mut challenges = app.challenges.lock().unwrap_or_else(PoisonError::into_inner);
    challenges.retain(|_, created| created.elapsed() < CHALLENGE_LIFE);
    challenges.insert(server_id.clone(), Instant::now());
    Ok(Json(Challenge { server_id }))
}

/// Mojang vouches for the account, so its Minecraft token never reaches us.
async fn login(State(app): Shared, Visitor(visitor): Visitor, Json(login): Json<Login>) -> Reply<Json<Session>> {
    app.logins.check(visitor)?;
    let created = app.challenges.lock().unwrap_or_else(PoisonError::into_inner).remove(&login.server_id);
    if !created.is_some_and(|created| created.elapsed() < CHALLENGE_LIFE) {
        return Err(refuse(StatusCode::UNAUTHORIZED, "this login attempt has expired, try again"));
    }
    let account = app.upstream.joined(&login.username, &login.server_id).await.map_err(unreachable_service("Mojang"))?;
    let account = account.ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "Mojang did not confirm this account"))?;
    if !app.store.is_allowed(&account.id)? {
        return Err(refuse(StatusCode::FORBIDDEN, "this account may not create events"));
    }
    Ok(Json(Session { token: app.store.open_session(&account)? }))
}

/// The signed-in account making the request.
struct Organiser(Account);

impl FromRequestParts<Arc<App>> for Organiser {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Reply<Self> {
        let token = parts.headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
        let account = match token {
            Some(token) => app.store.session(token)?,
            None => None,
        };
        account.map(Self).ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "sign in again"))
    }
}

impl App {
    fn find(&self, typed: &str) -> Reply<(String, StoredEvent)> {
        let unknown = || refuse(StatusCode::NOT_FOUND, "no event has this code");
        let code = normalize_code(typed).ok_or_else(unknown)?;
        let event = self.store.event(&code)?.ok_or_else(unknown)?;
        Ok((code, event))
    }

    /// The event, if `account` may publish to it. Others learn nothing more than from the code.
    fn managed(&self, typed: &str, account: &Account) -> Reply<(String, StoredEvent)> {
        let (code, event) = self.find(typed)?;
        if event.owner.id != account.id && !self.store.is_organiser(&code, &account.id)? {
            return Err(refuse(StatusCode::FORBIDDEN, "you do not organise this event"));
        }
        Ok((code, event))
    }

    fn owned(&self, typed: &str, account: &Account) -> Reply<String> {
        let (code, event) = self.find(typed)?;
        if event.owner.id != account.id {
            return Err(refuse(StatusCode::FORBIDDEN, "only the owner of the event can do this"));
        }
        Ok(code)
    }

    fn check_info(&self, code: Option<&str>, info: &EventInfo) -> Reply<()> {
        let bad = |reason: &str| Err(refuse(StatusCode::BAD_REQUEST, reason));
        if info.name.trim().is_empty() || info.name.chars().count() > 80 {
            return bad("the name must have 1 to 80 characters");
        }
        if info.description.chars().count() > 4000 {
            return bad("the description is limited to 4000 characters");
        }
        if info.address.len() > 255 || info.address.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return bad("the server address is not valid");
        }
        if info.memory_mb.is_some_and(|memory| !(1024..=65_536).contains(&memory)) {
            return bad("the recommended memory must be between 1 and 64 GB");
        }
        if let Some(banner) = &info.banner {
            let uploaded = match code {
                Some(code) => is_hash(banner, 64) && self.store.has_upload(code, banner)?,
                None => false,
            };
            if !uploaded {
                return bad("upload the banner to the event first");
            }
        }
        Ok(())
    }
}

// --- Players

async fn look_up(State(app): Shared, Visitor(visitor): Visitor, Path(code): Path<String>) -> Reply<Json<Event>> {
    app.lookups.check(visitor)?;
    let (code, event) = app.find(&code)?;
    if event.disabled {
        return Err(refuse(StatusCode::GONE, "this event is closed"));
    }
    Ok(Json(Event { code, info: event.info, organiser: event.owner.name, pack: event.pack }))
}

async fn count_install(State(app): Shared, Visitor(visitor): Visitor, Path(code): Path<String>) -> Reply<StatusCode> {
    app.lookups.check(visitor)?;
    let (code, _) = app.find(&code)?;
    app.store.count_install(&code)?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Organisers

async fn my_events(State(app): Shared, Organiser(account): Organiser) -> Reply<Json<Vec<ManagedEvent>>> {
    Ok(Json(app.store.managed_by(&account.id)?))
}

async fn create_event(State(app): Shared, Organiser(account): Organiser, Json(info): Json<EventInfo>) -> Reply<Json<Event>> {
    app.check_info(None, &info)?;
    let code = app.store.create_event(&account, &info)?;
    Ok(Json(Event { code, info, organiser: account.name, pack: None }))
}

async fn update_info(
    State(app): Shared,
    Organiser(account): Organiser,
    Path(code): Path<String>,
    Json(info): Json<EventInfo>,
) -> Reply<StatusCode> {
    let (code, _) = app.managed(&code, &account)?;
    app.check_info(Some(&code), &info)?;
    app.store.set_info(&code, &info)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn disable(State(app): Shared, Organiser(account): Organiser, Path(code): Path<String>) -> Reply<StatusCode> {
    app.store.set_disabled(&app.owned(&code, &account)?, true)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn enable(State(app): Shared, Organiser(account): Organiser, Path(code): Path<String>) -> Reply<StatusCode> {
    app.store.set_disabled(&app.owned(&code, &account)?, false)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_organiser(
    State(app): Shared,
    Organiser(account): Organiser,
    Path((code, name)): Path<(String, String)>,
) -> Reply<StatusCode> {
    let code = app.owned(&code, &account)?;
    if !app.store.add_organiser(&code, &name)? {
        return Err(refuse(StatusCode::NOT_FOUND, "this player is not allowed to organise events"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_organiser(
    State(app): Shared,
    Organiser(account): Organiser,
    Path((code, name)): Path<(String, String)>,
) -> Reply<StatusCode> {
    app.store.remove_organiser(&app.owned(&code, &account)?, &name)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn publish(
    State(app): Shared,
    Organiser(account): Organiser,
    Path(code): Path<String>,
    Json(request): Json<Publish>,
) -> Reply<Json<Published>> {
    let (code, _) = app.managed(&code, &account)?;
    let Publish { mut pack, fingerprints, may_redistribute } = request;
    pack.validate().map_err(|error| refuse(StatusCode::BAD_REQUEST, &error.to_string()))?;
    if pack.files.len() > MAX_PACK_FILES {
        return Err(refuse(StatusCode::BAD_REQUEST, "the pack has too many files"));
    }

    let on_platforms: Vec<&Fingerprint> = pack
        .files
        .iter()
        .filter(|file| PLATFORM_FOLDERS.iter().any(|folder| is_under(&file.path, folder)))
        .filter_map(|file| fingerprints.get(&file.sha256))
        .filter(|fingerprint| is_hash(&fingerprint.sha1, 40))
        .collect();
    let sha1: BTreeSet<&str> = on_platforms.iter().map(|fingerprint| fingerprint.sha1.as_str()).collect();
    let modrinth = app.upstream.modrinth(&sha1).await.map_err(unreachable_service("Modrinth"))?;
    let others: Vec<&Fingerprint> =
        on_platforms.into_iter().filter(|fingerprint| !modrinth.contains_key(&fingerprint.sha1)).collect();
    let curseforge = app.upstream.curseforge(&others).await.map_err(unreachable_service("CurseForge"))?;

    let ours = app.config.public_url.trim_end_matches('/');
    let (mut upload, mut blocked) = (Vec::new(), Vec::new());
    for file in &mut pack.files {
        let sha1 = fingerprints.get(&file.sha256).map(|fingerprint| &fingerprint.sha1);
        if let Some(url) = sha1.and_then(|sha1| modrinth.get(sha1)) {
            file.url.clone_from(url);
            continue;
        }
        match sha1.and_then(|sha1| Some((sha1, curseforge.get(sha1)?))) {
            Some((sha1, CurseForge::Available(url))) => {
                app.store.remember_curseforge(sha1, url)?;
                file.url = format!("{ours}/files/curseforge/{sha1}");
                continue;
            }
            Some((_, CurseForge::Blocked)) if !may_redistribute.contains(&file.sha256) => {
                blocked.push(file.path.clone());
                continue;
            }
            _ => {}
        }
        file.url = format!("{ours}/files/{}", file.sha256);
        if !app.store.has_upload(&code, &file.sha256)? {
            upload.push(file.path.clone());
        }
    }
    if !upload.is_empty() || !blocked.is_empty() {
        return Ok(Json(Published::Incomplete { upload, blocked }));
    }
    Ok(Json(Published::Done { version: app.store.publish(&code, pack)? }))
}

/// Publishes an earlier version again, as a new one: players always move forward.
async fn restore(
    State(app): Shared,
    Organiser(account): Organiser,
    Path((code, version)): Path<(String, u64)>,
) -> Reply<Json<Published>> {
    let (code, _) = app.managed(&code, &account)?;
    let pack = app.store.pack(&code, version)?.ok_or_else(|| refuse(StatusCode::NOT_FOUND, "this version is no longer kept"))?;
    Ok(Json(Published::Done { version: app.store.publish(&code, pack)? }))
}

async fn upload(
    State(app): Shared,
    Organiser(account): Organiser,
    Path((code, sha256)): Path<(String, String)>,
    body: Body,
) -> Reply<StatusCode> {
    let (code, _) = app.managed(&code, &account)?;
    if !is_hash(&sha256, 64) {
        return Err(refuse(StatusCode::BAD_REQUEST, "not a SHA-256"));
    }
    if app.store.has_upload(&code, &sha256)? {
        return Ok(StatusCode::NO_CONTENT);
    }
    let room = app.config.event_quota.saturating_sub(app.store.used_space(&code)?);
    let received = Incoming(app.store.incoming_file());
    let mut file = tokio::fs::File::create(&received.0).await.map_err(StoreError::from)?;
    let mut hasher = Sha256::new();
    let mut size = 0;
    let mut chunks = body.into_data_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| refuse(StatusCode::BAD_REQUEST, "the upload was interrupted"))?;
        size += chunk.len() as u64;
        if size > room {
            return Err(StoreError::QuotaExceeded.into());
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(StoreError::from)?;
    }
    file.sync_all().await.map_err(StoreError::from)?;
    drop(file);
    if hex(&hasher.finalize()) != sha256 {
        return Err(refuse(StatusCode::BAD_REQUEST, "the file was damaged during the upload"));
    }
    app.store.add_upload(&code, &sha256, size, &received.0, app.config.event_quota)?;
    Ok(StatusCode::NO_CONTENT)
}

/// A file being received, deleted unless it was moved to its final place.
struct Incoming(std::path::PathBuf);

impl Drop for Incoming {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// --- Files

async fn download(State(app): Shared, Path(sha256): Path<String>) -> Reply<Response> {
    let missing = || refuse(StatusCode::NOT_FOUND, "no such file");
    if !is_hash(&sha256, 64) {
        return Err(missing());
    }
    let file = tokio::fs::File::open(app.store.file(&sha256)).await.map_err(|_| missing())?;
    let size = file.metadata().await.map_err(StoreError::from)?.len();
    Ok(attachment(Some(size), Body::from_stream(tokio_util::io::ReaderStream::with_capacity(file, 64 * 1024))))
}

/// Passes a CurseForge file through without keeping it: only our key can fetch it.
// ponytail: open to anyone who knows the hash of a published file. Require a code if bandwidth is abused.
async fn download_curseforge(State(app): Shared, Path(sha1): Path<String>) -> Reply<Response> {
    let url = app.store.curseforge_url(&sha1)?.ok_or_else(|| refuse(StatusCode::NOT_FOUND, "no such file"))?;
    let file = app.upstream.curseforge_file(&url).await.map_err(unreachable_service("CurseForge"))?;
    Ok(attachment(file.content_length(), Body::from_stream(file.bytes_stream())))
}

/// Never displayed by a browser, whatever an organiser uploaded.
fn attachment(size: Option<u64>, body: Body) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    let mut set = |name, value: &'static str| headers.insert(name, header::HeaderValue::from_static(value));
    set(header::CONTENT_TYPE, "application/octet-stream");
    set(header::CONTENT_DISPOSITION, "attachment");
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(header::CACHE_CONTROL, "public, max-age=31536000, immutable");
    if let Some(size) = size {
        headers.insert(header::CONTENT_LENGTH, size.into());
    }
    response
}

// --- Limits and errors

/// The address a request comes from.
struct Visitor(IpAddr);

impl FromRequestParts<Arc<App>> for Visitor {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Reply<Self> {
        let direct = parts.extensions.get::<ConnectInfo<SocketAddr>>().map(|info| info.0.ip());
        let forwarded = app.config.address_header.as_ref().and_then(|name| forwarded_for(&parts.headers, name));
        let visitor = forwarded.or(direct);
        visitor.map(Self).ok_or_else(|| refuse(StatusCode::BAD_REQUEST, "unknown address"))
    }
}

/// The last address is the one our own proxy added; visitors can forge the others.
fn forwarded_for(headers: &HeaderMap, name: &HeaderName) -> Option<IpAddr> {
    let last = headers.get_all(name).iter().next_back()?;
    last.to_str().ok()?.rsplit(',').next()?.trim().parse().ok()
}

/// Counts requests per address, and forgets every address each minute.
struct Limiter {
    per_minute: u32,
    window: Mutex<(Instant, HashMap<IpAddr, u32>)>,
}

impl Limiter {
    fn new(per_minute: u32) -> Self {
        Self { per_minute, window: Mutex::new((Instant::now(), HashMap::new())) }
    }

    fn check(&self, visitor: IpAddr) -> Reply<()> {
        // One home or attacker usually owns a whole /64.
        let visitor = match visitor.to_canonical() {
            IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from_bits(ip.to_bits() >> 64 << 64)),
            ip => ip,
        };
        let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        if window.0.elapsed() >= Duration::from_secs(60) {
            *window = (Instant::now(), HashMap::new());
        }
        let count = window.1.entry(visitor).or_default();
        *count += 1;
        if *count > self.per_minute {
            return Err(refuse(StatusCode::TOO_MANY_REQUESTS, "too many attempts, wait a minute"));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Refusal(StatusCode, String);

fn refuse(status: StatusCode, reason: &str) -> Refusal {
    Refusal(status, reason.to_owned())
}

fn unreachable_service(name: &'static str) -> impl Fn(anyhow::Error) -> Refusal {
    move |error| {
        tracing::warn!("{name}: {error:#}");
        refuse(StatusCode::BAD_GATEWAY, &format!("{name} is not answering, try again later"))
    }
}

impl From<StoreError> for Refusal {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::QuotaExceeded => refuse(StatusCode::PAYLOAD_TOO_LARGE, &error.to_string()),
            _ => {
                tracing::error!("{error}");
                refuse(StatusCode::INTERNAL_SERVER_ERROR, "the server had a problem")
            }
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, Json(Problem { error: self.1 })).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use echo_shared::{FORMAT, Loader, Pack, PackFile};
    use reqwest::{Client, Method, RequestBuilder};
    use serde::Deserialize;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;

    /// Our server, talking to stand-ins for Mojang, Modrinth and CurseForge.
    struct Fixture {
        url: String,
        http: Client,
        _data: tempfile::TempDir,
    }

    fn sha256(text: &str) -> String {
        hex(&Sha256::digest(text))
    }

    /// A made-up SHA-1 that the stand-ins recognise by its first digit.
    fn fake_sha1(kind: char, text: &str) -> String {
        format!("{kind}{}", &sha256(text)[..39])
    }

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        });
        format!("http://{address}")
    }

    fn stand_ins() -> Router {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Joined {
            username: String,
            server_id: String,
        }
        Router::new()
            // Everybody has joined, except the player called Liar.
            .route("/session/minecraft/hasJoined", get(|query: axum::extract::Query<Joined>| async move {
                assert_eq!(query.server_id.len(), 40);
                if query.username == "Liar" {
                    return StatusCode::NO_CONTENT.into_response();
                }
                Json(json!({ "id": format!("id-{}", query.username), "name": query.username })).into_response()
            }))
            .route("/v2/version_files", post(|Json(body): Json<Value>| async move {
                let found = body["hashes"].as_array().unwrap().iter().filter_map(|hash| hash.as_str()).filter(|hash| hash.starts_with('a'));
                let versions: BTreeMap<_, _> = found
                    .map(|hash| (hash.to_owned(), json!({ "files": [
                        { "hashes": { "sha1": hash, "sha512": "x" }, "url": format!("https://cdn.modrinth.com/{hash}.jar") },
                        { "hashes": { "sha1": "other", "sha512": "x" }, "url": "https://cdn.modrinth.com/other.jar" },
                    ] })))
                    .collect();
                Json(versions)
            }))
            .route("/v1/fingerprints/432", post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["x-api-key"], "secret-key");
                let matches: Vec<_> = body["fingerprints"].as_array().unwrap().iter().filter_map(|fingerprint| {
                    let (sha1, url) = match fingerprint.as_u64()? {
                        1 => (fake_sha1('c', "open"), json!("https://edge.forgecdn.net/files/1/2/open.jar")),
                        2 => (fake_sha1('c', "closed"), Value::Null),
                        // Same fingerprint as a personal mod, but a different file.
                        3 => (fake_sha1('c', "collision"), json!("https://edge.forgecdn.net/files/1/2/x.jar")),
                        _ => return None,
                    };
                    Some(json!({ "id": 1, "file": { "hashes": [{ "value": "md5", "algo": 2 }, { "value": sha1, "algo": 1 }], "downloadUrl": url } }))
                }).collect();
                Json(json!({ "data": { "exactMatches": matches } }))
            }))
    }

    impl Fixture {
        async fn new(allowed: &[&str]) -> Self {
            let data = tempfile::tempdir().unwrap();
            let store = Store::open(data.path()).unwrap();
            for name in allowed {
                store.allow(&Account { id: format!("id-{name}"), name: name.to_string() }).unwrap();
            }
            let others = serve(stand_ins()).await;
            let mut upstream = Upstream::new(Some("secret-key".into())).unwrap();
            upstream.mojang_sessions = others.clone();
            upstream.modrinth = others.clone();
            upstream.curseforge = others;
            let config = Config { public_url: "https://echo.test/".into(), address_header: Some(HeaderName::from_static("x-forwarded-for")), event_quota: 100 };
            let url = serve(router(store, upstream, config)).await;
            Self { url, http: Client::new(), _data: data }
        }

        fn call(&self, method: Method, path: &str, token: &str) -> RequestBuilder {
            self.http.request(method, format!("{}{path}", self.url)).bearer_auth(token)
        }

        async fn try_login(&self, username: &str) -> reqwest::Response {
            let challenge: Challenge = self.call(Method::POST, "/api/auth/challenge", "").send().await.unwrap().json().await.unwrap();
            let login = Login { server_id: challenge.server_id, username: username.into() };
            self.call(Method::POST, "/api/auth/login", "").json(&login).send().await.unwrap()
        }

        async fn login(&self, username: &str) -> String {
            self.try_login(username).await.json::<Session>().await.unwrap().token
        }

        async fn create(&self, token: &str) -> String {
            let info = EventInfo { name: "Party".into(), ..Default::default() };
            let event: Event = self.call(Method::POST, "/api/events", token).json(&info).send().await.unwrap().json().await.unwrap();
            event.code
        }

        async fn publish(&self, code: &str, token: &str, request: &Publish) -> Published {
            let reply = self.call(Method::POST, &format!("/api/events/{code}/publish"), token).json(request).send().await.unwrap();
            assert_eq!(reply.status(), 200);
            reply.json().await.unwrap()
        }

        async fn upload(&self, code: &str, token: &str, sha256: &str, text: &str) -> StatusCode {
            let path = format!("/api/events/{code}/files/{sha256}");
            self.call(Method::PUT, &path, token).body(text.to_owned()).send().await.unwrap().status()
        }

        async fn status(&self, method: Method, path: &str, token: &str) -> StatusCode {
            self.call(method, path, token).send().await.unwrap().status()
        }

        async fn look_up(&self, code: &str) -> Event {
            self.call(Method::GET, &format!("/api/events/{code}"), "").send().await.unwrap().json().await.unwrap()
        }
    }

    /// Files are `(path, content, first digit of the SHA-1, CurseForge fingerprint)`.
    fn request(files: &[(&str, &str, char, u32)]) -> Publish {
        Publish {
            pack: Pack {
                format: FORMAT,
                version: 99,
                minecraft: "1.21.1".into(),
                loader: Loader::Fabric,
                loader_version: "0.20.1".into(),
                files: files
                    .iter()
                    .map(|(path, text, ..)| PackFile {
                        path: path.to_string(),
                        size: text.len() as u64,
                        sha256: sha256(text),
                        url: "https://evil.test/".into(),
                        option: None,
                    })
                    .collect(),
                locks: vec![],
                player_owned: vec![],
                options: vec![],
            },
            fingerprints: files
                .iter()
                .map(|(_, text, kind, curseforge)| (sha256(text), Fingerprint { sha1: fake_sha1(*kind, text), curseforge: *curseforge }))
                .collect(),
            may_redistribute: vec![],
        }
    }

    #[tokio::test]
    async fn only_confirmed_and_allowed_accounts_can_sign_in() {
        let f = Fixture::new(&["Owner", "Liar"]).await;
        assert_eq!(f.try_login("Liar").await.status(), 401);
        assert_eq!(f.try_login("Stranger").await.status(), 403);
        assert_eq!(f.try_login("Owner").await.status(), 200);
        // A challenge we never issued.
        let login = Login { server_id: "0".repeat(40), username: "Owner".into() };
        assert_eq!(f.call(Method::POST, "/api/auth/login", "").json(&login).send().await.unwrap().status(), 401);
        assert_eq!(f.status(Method::GET, "/api/events", "").await, 401);
        assert_eq!(f.status(Method::GET, "/api/events", "wrong").await, 401);
    }

    #[tokio::test]
    async fn each_file_gets_the_right_source() {
        let f = Fixture::new(&["Owner"]).await;
        let token = f.login("Owner").await;
        let code = f.create(&token).await;
        assert_eq!(f.look_up(&code).await.pack, None);

        let mut wanted = request(&[
            ("mods/modrinth.jar", "modrinth", 'a', 0),
            ("mods/open.jar", "open", 'c', 1),
            ("mods/closed.jar", "closed", 'c', 2),
            ("mods/personal.jar", "personal", 'b', 3),
            ("config/a.toml", "config", 'a', 0),
        ]);
        let missing = Published::Incomplete {
            upload: vec!["mods/personal.jar".into(), "config/a.toml".into()],
            blocked: vec!["mods/closed.jar".into()],
        };
        assert_eq!(f.publish(&code, &token, &wanted).await, missing);

        wanted.may_redistribute = vec![sha256("closed")];
        for text in ["personal", "config", "closed"] {
            assert_eq!(f.upload(&code, &token, &sha256(text), text).await, 204);
        }
        assert_eq!(f.publish(&code, &token, &wanted).await, Published::Done { version: 1 });

        // Typed carelessly, by someone who is not signed in.
        let typed = code.to_lowercase().replace('-', "");
        let event = f.look_up(&typed).await;
        assert_eq!((event.organiser.as_str(), &event.code), ("Owner", &code));
        let pack = event.pack.unwrap();
        assert_eq!(pack.version, 1);
        let urls: Vec<_> = pack.files.iter().map(|file| file.url.clone()).collect();
        assert_eq!(urls, [
            format!("https://cdn.modrinth.com/{}.jar", fake_sha1('a', "modrinth")),
            format!("https://echo.test/files/curseforge/{}", fake_sha1('c', "open")),
            format!("https://echo.test/files/{}", sha256("closed")),
            format!("https://echo.test/files/{}", sha256("personal")),
            format!("https://echo.test/files/{}", sha256("config")),
        ]);

        let file = f.call(Method::GET, &format!("/files/{}", sha256("personal")), "").send().await.unwrap();
        assert_eq!(file.headers()["content-type"], "application/octet-stream");
        assert_eq!(file.text().await.unwrap(), "personal");
        for path in ["/files/..%2Fecho.db", "/files/echo.db", "/files/curseforge/unknown"] {
            assert_eq!(f.status(Method::GET, path, "").await, 404, "{path}");
        }
    }

    #[tokio::test]
    async fn organisers_publish_but_only_the_owner_controls_the_event() {
        let f = Fixture::new(&["Owner", "Helper", "Other"]).await;
        let (owner, helper, other) = (f.login("Owner").await, f.login("Helper").await, f.login("Other").await);
        let code = f.create(&owner).await;
        let path = |rest: &str| format!("/api/events/{code}/{rest}");

        assert_eq!(f.upload(&code, &helper, &sha256("x"), "x").await, 403);
        assert_eq!(f.status(Method::PUT, &path("organisers/Stranger"), &owner).await, 404);
        assert_eq!(f.status(Method::PUT, &path("organisers/helper"), &owner).await, 204);
        assert_eq!(f.publish(&code, &helper, &request(&[])).await, Published::Done { version: 1 });
        assert_eq!(f.status(Method::PUT, &path("disabled"), &helper).await, 403);
        assert_eq!(f.status(Method::PUT, &path("organisers/Other"), &helper).await, 403);
        assert_eq!(f.status(Method::POST, &path("restore/1"), &other).await, 403);

        let events: Vec<ManagedEvent> = f.call(Method::GET, "/api/events", &helper).send().await.unwrap().json().await.unwrap();
        assert_eq!((events.len(), events[0].is_owner, &events[0].organisers), (1, false, &vec!["Helper".to_string()]));

        assert_eq!(f.status(Method::PUT, &path("disabled"), &owner).await, 204);
        assert_eq!(f.status(Method::GET, &format!("/api/events/{code}"), "").await, 410);
        assert_eq!(f.status(Method::DELETE, &path("disabled"), &owner).await, 204);
        assert_eq!(f.status(Method::GET, &format!("/api/events/{code}"), "").await, 200);
        assert_eq!(f.status(Method::DELETE, &path("organisers/Helper"), &owner).await, 204);
        assert_eq!(f.upload(&code, &helper, &sha256("x"), "x").await, 403);
    }

    #[tokio::test]
    async fn old_versions_can_be_restored_until_they_are_dropped_with_their_files() {
        let f = Fixture::new(&["Owner"]).await;
        let token = f.login("Owner").await;
        let code = f.create(&token).await;
        for version in 1..=6 {
            let text = format!("v{version}");
            f.upload(&code, &token, &sha256(&text), &text).await;
            assert_eq!(f.publish(&code, &token, &request(&[("config/a", &text, 'b', 0)])).await, Published::Done { version });
        }
        let has = async |text: &str| f.status(Method::GET, &format!("/files/{}", sha256(text)), "").await == 200;
        assert!(!has("v1").await);
        assert!(has("v2").await);
        assert_eq!(f.status(Method::POST, &format!("/api/events/{code}/restore/1"), &token).await, 404);
        assert_eq!(f.status(Method::POST, &format!("/api/events/{code}/restore/2"), &token).await, 200);
        let pack = f.look_up(&code).await.pack.unwrap();
        assert_eq!((pack.version, &pack.files[0].sha256), (7, &sha256("v2")));
        // Version 2 itself is gone, but its file lives on in version 7.
        assert!(has("v2").await);
    }

    #[tokio::test]
    async fn uploads_are_checked_and_limited() {
        let f = Fixture::new(&["Owner"]).await;
        let token = f.login("Owner").await;
        let code = f.create(&token).await;
        assert_eq!(f.upload(&code, &token, &sha256("good"), "evil").await, 400);
        assert_eq!(f.upload(&code, &token, "..%2Fecho.db", "evil").await, 400);
        let big = "x".repeat(60);
        assert_eq!(f.upload(&code, &token, &sha256(&big), &big).await, 204);
        let more = "y".repeat(60);
        assert_eq!(f.upload(&code, &token, &sha256(&more), &more).await, 413);
        // Nothing half-received stays behind.
        assert_eq!(std::fs::read_dir(f._data.path().join("files")).unwrap().count(), 1);

        let mut bad = request(&[("../a", "a", 'b', 0)]);
        let publish = format!("/api/events/{code}/publish");
        assert_eq!(f.call(Method::POST, &publish, &token).json(&bad).send().await.unwrap().status(), 400);
        bad.pack.files.clear();
        bad.pack.minecraft = "../1.21".into();
        assert_eq!(f.call(Method::POST, &publish, &token).json(&bad).send().await.unwrap().status(), 400);
    }

    #[tokio::test]
    async fn guessing_codes_is_slowed_down_per_visitor() {
        let f = Fixture::new(&[]).await;
        // Visitors can add addresses of their own; only the last one comes from our proxy.
        let guess = async |forged: u32, real: &str| {
            let request = f.call(Method::GET, "/api/events/AAAA-AAAA", "").header("x-forwarded-for", format!("10.0.0.{forged}, {real}"));
            request.send().await.unwrap().status()
        };
        for attempt in 0..30 {
            assert_eq!(guess(attempt, "2001:db8::1").await, 404);
        }
        assert_eq!(guess(31, "2001:db8::2").await, 429);
        assert_eq!(guess(31, "2001:db8:1::1").await, 404);
    }
}
