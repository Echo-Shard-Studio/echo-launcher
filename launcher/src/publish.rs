//! What organisers do: describe events and publish their packs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use echo_shared::api::*;
use echo_shared::{FORMAT, Loader, Lock, LockMode, Pack, PackError, PackFile, PackOption, sha256_file};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use lighty_launcher::auth::ExposeSecret as _;
use lighty_launcher::prelude::{LoaderExtensions as _, UserProfile};
use reqwest::{Body, Client, Method, StatusCode};
use rust_i18n::t;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::io::AsyncReadExt as _;

use crate::events::{MAX_BANNER, Server, is_picture};
use crate::worker::version;

const MOJANG_SESSIONS: &str = "https://sessionserver.mojang.com";
const PARALLEL_UPLOADS: usize = 4;
/// What packs usually contain. The rest of a game folder is private or useless to players.
const USUAL: [&str; 8] = ["mods", "config", "defaultconfigs", "resourcepacks", "shaderpacks", "datapacks", "kubejs", "scripts"];

/// Why an organiser's request failed.
#[derive(Debug, Clone, PartialEq)]
pub enum Trouble {
    /// The session expired.
    Session,
    /// Mojang does not vouch for the account.
    Unconfirmed,
    NotAllowed,
    NotFound,
    Full,
    TooManyAttempts,
    /// Modrinth, CurseForge or the file storage.
    Service,
    ServerDown,
    NoConnection,
    /// Something to fix on this computer, already explained.
    Local(String),
}

impl Trouble {
    pub fn message(&self) -> String {
        t!(match self {
            Self::Local(message) => return message.clone(),
            Self::Session | Self::Unconfirmed => "not_confirmed",
            Self::NotAllowed => "not_organiser",
            Self::NotFound => "not_found",
            Self::Full => "event_full",
            Self::TooManyAttempts => "too_many_attempts",
            Self::Service => "service_down",
            Self::ServerDown => "server_down",
            Self::NoConnection => "no_connection",
        })
        .into()
    }
}

impl From<reqwest::Error> for Trouble {
    fn from(error: reqwest::Error) -> Self {
        // Storage links are secret while they last.
        tracing::warn!("{:#}", anyhow::Error::from(error.without_url()));
        Self::NoConnection
    }
}

/// What happens to a file or folder of the game folder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rule {
    LeaveOut,
    /// Players may change it.
    Free,
    Locked(LockMode),
}

/// A file or folder directly inside the game folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub is_folder: bool,
    pub size: u64,
    pub rule: Rule,
}

/// The versions a game folder was made for.
#[derive(Debug, Clone, PartialEq)]
pub struct Versions {
    pub minecraft: String,
    pub loader: Loader,
    pub loader_version: String,
}

/// An extra, and where its file is now. Its id stays when the file changes name, so players keep their choice.
#[derive(Debug, Clone, PartialEq)]
pub struct Extra {
    pub option: PackOption,
    pub path: String,
}

/// A pack about to be published.
#[derive(Debug, Clone)]
pub struct Draft {
    pub code: String,
    pub folder: PathBuf,
    pub minecraft: String,
    pub loader: Loader,
    pub loader_version: String,
    pub entries: Vec<Entry>,
    // ponytail: one file per extra. Let an extra hold several if organisers ask for it.
    pub extras: Vec<Extra>,
    /// Paths the organiser confirmed they may share.
    pub may_share: Vec<String>,
}

#[derive(Debug)]
pub enum Outcome {
    Published,
    /// Paths whose CurseForge author blocks other downloads.
    Blocked(Vec<String>),
}

/// What the folder contains, with the rules of `pack` or sensible ones for a first version.
pub fn entries(folder: &Path, pack: Option<&Pack>) -> std::io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let is_folder = entry.file_type()?.is_dir();
        let name = entry.file_name().to_string_lossy().into_owned();
        let rule = match pack {
            Some(pack) => match pack.locks.iter().find(|lock| lock.folder == name) {
                Some(lock) => Rule::Locked(lock.mode),
                None if pack.files.iter().any(|file| echo_shared::is_under(&file.path, &name)) => Rule::Free,
                None => Rule::LeaveOut,
            },
            None if is_folder && USUAL.contains(&name.as_str()) => Rule::Free,
            None => Rule::LeaveOut,
        };
        entries.push(Entry { size: size(&entry.path())?, name, is_folder, rule });
    }
    entries.sort_by_key(|entry| (!entry.is_folder, entry.name.to_lowercase()));
    Ok(entries)
}

/// The game folder inside `picked`, which may be the instance holding it.
pub fn game_folder(picked: PathBuf) -> PathBuf {
    let inside = [".minecraft", "minecraft"].map(|name| picked.join(name));
    match inside.into_iter().find(|folder| folder.is_dir()) {
        Some(folder) if !picked.join("mods").is_dir() => folder,
        _ => picked,
    }
}

/// Reads the versions from what Prism Launcher, MultiMC or CurseForge keep beside the game.
pub fn versions(folder: &Path) -> Option<Versions> {
    let json = |path: PathBuf| serde_json::from_slice::<serde_json::Value>(&std::fs::read(path).ok()?).ok();
    let loader = |name: &str| match name {
        "net.fabricmc.fabric-loader" | "fabric" => Some(Loader::Fabric),
        "org.quiltmc.quilt-loader" | "quilt" => Some(Loader::Quilt),
        "net.minecraftforge" | "forge" => Some(Loader::Forge),
        "net.neoforged" | "neoforge" => Some(Loader::NeoForge),
        _ => None,
    };
    if let Some(instance) = json(folder.parent()?.join("mmc-pack.json")) {
        let parts: Vec<(&str, &str)> =
            instance["components"].as_array()?.iter().filter_map(|part| Some((part["uid"].as_str()?, part["version"].as_str()?))).collect();
        let minecraft = parts.iter().find(|(uid, _)| *uid == "net.minecraft")?.1.to_owned();
        let found = parts.iter().find_map(|(uid, version)| Some((loader(uid)?, (*version).to_owned())));
        let (loader, loader_version) = found.unwrap_or((Loader::Vanilla, String::new()));
        return Some(Versions { minecraft, loader, loader_version });
    }
    let instance = json(folder.join("minecraftinstance.json"))?;
    let minecraft = instance["gameVersion"].as_str().or(instance["baseModLoader"]["minecraftVersion"].as_str())?.to_owned();
    // Such as "neoforge-21.1.90" or "fabric-0.16.14-1.21.1".
    let found = instance["baseModLoader"]["name"].as_str().and_then(|name| {
        let (name, version) = name.split_once('-')?;
        Some((loader(name)?, version.strip_suffix(&format!("-{minecraft}")).unwrap_or(version).to_owned()))
    });
    let (loader, loader_version) = found.unwrap_or((Loader::Vanilla, String::new()));
    Some(Versions { minecraft, loader, loader_version })
}

/// The extras of `pack`, following files whose version changed.
pub fn extras(folder: &Path, pack: &Pack) -> Vec<Extra> {
    let file = |id: &str| pack.files.iter().find(|file| file.option.as_deref() == Some(id));
    let extras = pack.options.iter().filter_map(|option| Some((option, file(&option.id)?)));
    extras.map(|(option, file)| Extra { option: option.clone(), path: follow(folder, &file.path) }).collect()
}

/// Where a file went, if exactly one other file has the same name but for its version.
fn follow(folder: &Path, path: &str) -> String {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    if folder.join(path).exists() {
        return path.to_owned();
    }
    let entries = std::fs::read_dir(folder.join(parent)).into_iter().flatten().flatten();
    let names = entries.filter_map(|entry| entry.file_name().into_string().ok());
    let mut same = names.filter(|other| nameless_version(other) == nameless_version(name));
    match (same.next(), same.next()) {
        (Some(new), None) if parent.is_empty() => new,
        (Some(new), None) => format!("{parent}/{new}"),
        _ => path.to_owned(),
    }
}

/// `sodium-fabric-0.6.13+mc1.21.1.jar` becomes `sodium-fabric` and `jar`.
fn nameless_version(name: &str) -> (String, String) {
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let mut parts = stem.split_inclusive(['-', '_', '+', ' ']);
    let is_version = |part: &str| part.trim_start_matches(['v', 'V', '[', '(']).starts_with(|c: char| c.is_ascii_digit());
    let mut kept: String = parts.next().unwrap_or_default().into();
    kept.extend(parts.take_while(|part| !is_version(part) && !part.to_lowercase().starts_with("mc1")));
    (kept.trim_end_matches(['-', '_', '+', ' ']).to_lowercase(), extension.to_lowercase())
}

fn size(path: &Path) -> std::io::Result<u64> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() {
        return Ok(metadata.len());
    }
    std::fs::read_dir(path)?.map(|entry| size(&entry?.path())).sum()
}

/// Reads the chosen files. Also gives where each one is, by path in the pack.
fn scan(draft: &Draft) -> Result<(Publish, BTreeMap<String, PathBuf>), Trouble> {
    let mut found = BTreeMap::new();
    for entry in draft.entries.iter().filter(|entry| entry.rule != Rule::LeaveOut) {
        walk(&draft.folder.join(&entry.name), entry.name.clone(), &mut found)?;
    }
    if let Some(lost) = draft.extras.iter().find(|extra| !found.contains_key(&extra.path)) {
        return Err(Trouble::Local(t!("extra_missing", name = lost.option.name).into()));
    }
    let (mut files, mut fingerprints) = (Vec::new(), BTreeMap::new());
    for (path, source) in &found {
        let unreadable = |error| unreadable(path, &error);
        let sha256 = sha256_file(source).map_err(unreadable)?;
        fingerprints.insert(sha256.clone(), Fingerprint::of_file(source).map_err(unreadable)?);
        files.push(PackFile {
            path: path.clone(),
            size: source.metadata().map_err(unreadable)?.len(),
            sha256,
            url: String::new(),
            option: draft.extras.iter().find(|extra| extra.path == *path).map(|extra| extra.option.id.clone()),
        });
    }
    let may_share = files.iter().filter(|file| draft.may_share.contains(&file.path)).map(|file| file.sha256.clone()).collect();
    let locks = draft.entries.iter().filter_map(|entry| match entry.rule {
        Rule::Locked(mode) => Some(Lock { folder: entry.name.clone(), mode }),
        _ => None,
    });
    let pack = Pack {
        format: FORMAT,
        version: 0,
        minecraft: draft.minecraft.trim().into(),
        loader: draft.loader,
        loader_version: if draft.loader == Loader::Vanilla { String::new() } else { draft.loader_version.trim().into() },
        locks: locks.collect(),
        files,
        player_owned: vec![],
        options: draft.extras.iter().map(|extra| extra.option.clone()).collect(),
    };
    pack.validate().map_err(|error| {
        Trouble::Local(match error {
            PackError::Version => t!("bad_version").into(),
            PackError::Path(path) | PackError::Duplicate(path) => t!("bad_file_name", path = path).into(),
            other => other.to_string(),
        })
    })?;
    Ok((Publish { pack, fingerprints, may_redistribute: may_share }, found))
}

fn walk(source: &Path, path: String, found: &mut BTreeMap<String, PathBuf>) -> Result<(), Trouble> {
    let unreadable = |error| unreadable(&path, &error);
    let kind = source.symlink_metadata().map_err(unreadable)?.file_type();
    if kind.is_dir() {
        for entry in std::fs::read_dir(source).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            let Ok(name) = entry.file_name().into_string() else {
                return Err(Trouble::Local(t!("bad_file_name", path = entry.path().display()).into()));
            };
            walk(&entry.path(), format!("{path}/{name}"), found)?;
        }
    } else if kind.is_file() {
        found.insert(path, source.to_owned());
    } else {
        // A link could publish anything on this computer.
        return Err(Trouble::Local(t!("is_link", path = path).into()));
    }
    Ok(())
}

fn unreadable(path: &str, error: &std::io::Error) -> Trouble {
    tracing::warn!("{path}: {error}");
    Trouble::Local(t!("unreadable", path = path).into())
}

impl Server {
    /// Mojang tells the server who we are, so our Minecraft token never goes there.
    pub async fn log_in(&self, profile: &UserProfile) -> Result<String, Trouble> {
        let Challenge { server_id } = self.call(Method::POST, "auth/challenge", "", &()).await?;
        let token = profile.access_token.as_ref().ok_or(Trouble::Unconfirmed)?;
        let join = json!({
            "accessToken": token.expose_secret(),
            "selectedProfile": profile.uuid.replace('-', ""),
            "serverId": server_id,
        });
        let request = self.http.post(format!("{MOJANG_SESSIONS}/session/minecraft/join")).json(&join);
        let status = request.timeout(Duration::from_secs(20)).send().await?.status();
        if !status.is_success() {
            tracing::warn!("joining for the login: Mojang answered {status}");
            return Err(if status.is_server_error() { Trouble::ServerDown } else { Trouble::Unconfirmed });
        }
        let login = Login { server_id, username: profile.username.clone() };
        match self.call::<Session>(Method::POST, "auth/login", "", &login).await {
            Err(Trouble::Session) => Err(Trouble::Unconfirmed),
            session => Ok(session?.token),
        }
    }

    pub async fn managed(&self, token: &str) -> Result<Vec<ManagedEvent>, Trouble> {
        self.call(Method::GET, "events", token, &()).await
    }

    /// Creates the event when it has no code yet. Gives its code.
    pub async fn save_event(&self, token: &str, code: Option<String>, info: &EventInfo) -> Result<String, Trouble> {
        let Some(code) = code else {
            return Ok(self.call::<Event>(Method::POST, "events", token, info).await?.code);
        };
        self.call::<()>(Method::PUT, &format!("events/{code}"), token, info).await?;
        Ok(code)
    }

    /// Gives the SHA-256 to put in the event.
    pub async fn upload_banner(&self, token: &str, code: &str, path: &Path) -> Result<String, Trouble> {
        let name = path.display().to_string();
        let content = std::fs::metadata(path).and_then(|file| if file.len() > MAX_BANNER { Ok(vec![]) } else { std::fs::read(path) });
        if !is_picture(&content.map_err(|error| unreadable(&name, &error))?) {
            return Err(Trouble::Local(t!("bad_banner", size = MAX_BANNER >> 20).into()));
        }
        let sha256 = sha256_file(path).map_err(|error| unreadable(&name, &error))?;
        self.upload(token, code, &sha256, path, |_| ()).await?;
        Ok(sha256)
    }

    pub async fn restore(&self, token: &str, code: &str, version: u64) -> Result<(), Trouble> {
        self.call::<Published>(Method::POST, &format!("events/{code}/restore/{version}"), token, &()).await.map(drop)
    }

    pub async fn set_closed(&self, token: &str, code: &str, closed: bool) -> Result<(), Trouble> {
        let method = if closed { Method::PUT } else { Method::DELETE };
        self.call(method, &format!("events/{code}/disabled"), token, &()).await
    }

    pub async fn set_organiser(&self, token: &str, code: &str, name: &str, member: bool) -> Result<(), Trouble> {
        // It becomes part of an address.
        let valid = (1..=16).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        let unknown = || Trouble::Local(t!("unknown_organiser").into());
        if !valid {
            return Err(unknown());
        }
        let method = if member { Method::PUT } else { Method::DELETE };
        match self.call(method, &format!("events/{code}/organisers/{name}"), token, &()).await {
            Err(Trouble::NotFound) => Err(unknown()),
            result => result,
        }
    }

    /// Publishes the pack, sending only the files the server lacks. `sent` gives bytes done and in total.
    pub async fn publish(&self, token: &str, draft: &Draft, sent: impl Fn(u64, u64)) -> Result<Outcome, Trouble> {
        let owned = draft.clone();
        let scanned = tokio::task::spawn_blocking(move || scan(&owned)).await;
        let (publish, sources) = scanned.map_err(|_| Trouble::Local(t!("publish_failed").into()))??;
        let Pack { minecraft, loader, loader_version, .. } = &publish.pack;
        if let Err(error) = version(minecraft, *loader, loader_version).get_metadata().await {
            tracing::warn!("looking for {minecraft} {loader:?} {loader_version}: {error}");
            return Err(Trouble::Local(t!("no_such_version", minecraft = minecraft, loader = format!("{loader:?}"), version = loader_version).into()));
        }
        let path = format!("events/{}/publish", draft.code);
        let missing = match self.call(Method::POST, &path, token, &publish).await? {
            Published::Done { .. } => return Ok(Outcome::Published),
            Published::Incomplete { blocked, .. } if !blocked.is_empty() => return Ok(Outcome::Blocked(blocked)),
            Published::Incomplete { upload, .. } => upload,
        };
        // Two paths may share the same content: send it once.
        let files = publish.pack.files.iter().filter(|file| missing.contains(&file.path));
        let files: BTreeMap<&str, &PackFile> = files.map(|file| (file.sha256.as_str(), file)).collect();
        let total = files.values().map(|file| file.size).sum();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (report, stop) = tokio::sync::watch::channel(());
        let uploads = stream::iter(files.into_iter().map(|(sha256, file)| {
            let (done, report) = (done.clone(), report.clone());
            let progress = move |bytes| {
                done.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
                report.send_replace(());
            };
            self.upload(token, &draft.code, sha256, &sources[&file.path], progress)
        }))
        .buffer_unordered(PARALLEL_UPLOADS)
        .try_collect::<()>();
        let watch = async {
            let mut stop = stop;
            while stop.changed().await.is_ok() {
                sent(done.load(std::sync::atomic::Ordering::Relaxed), total);
            }
            std::future::pending::<()>().await;
        };
        tokio::select! {
            result = uploads => result?,
            () = watch => {}
        }
        match self.call(Method::POST, &path, token, &publish).await? {
            Published::Done { .. } => Ok(Outcome::Published),
            Published::Incomplete { .. } => Err(Trouble::Local(t!("publish_failed").into())),
        }
    }

    async fn upload(
        &self,
        token: &str,
        code: &str,
        sha256: &str,
        source: &Path,
        progress: impl Fn(u64) + Send + Sync + 'static,
    ) -> Result<(), Trouble> {
        let name = source.display().to_string();
        let size = std::fs::metadata(source).map_err(|error| unreadable(&name, &error))?.len();
        let path = format!("events/{code}/files/{sha256}");
        let Upload::Send { url, headers } = self.call(Method::POST, &path, token, &UploadRequest { size }).await? else {
            progress(size);
            return Ok(());
        };
        let file = tokio::fs::File::open(source).await.map_err(|error| unreadable(&name, &error))?;
        let content = stream::try_unfold((file, progress), |(mut file, progress)| async move {
            let mut buffer = vec![0; 64 * 1024];
            let read = file.read(&mut buffer).await?;
            buffer.truncate(read);
            progress(read as u64);
            Ok::<_, std::io::Error>((read > 0).then_some((buffer, (file, progress))))
        });
        // Not the usual client: it gives up when no answer comes for a while, as during a long upload.
        let http = Client::builder().connect_timeout(Duration::from_secs(10)).build()?;
        let request = headers.iter().fold(http.put(url), |request, (name, value)| request.header(name, value));
        let status = request.body(Body::wrap_stream(content)).send().await?.status();
        if !status.is_success() {
            // Most likely the file changed since it was read.
            tracing::warn!("sending {name}: the storage answered {status}");
            return Err(Trouble::Local(t!("not_sent", path = name).into()));
        }
        match self.call(Method::POST, &path, token, &UploadRequest { size }).await? {
            Upload::Ready => Ok(()),
            Upload::Send { .. } => Err(Trouble::Local(t!("not_sent", path = name).into())),
        }
    }

    async fn call<T: DeserializeOwned>(&self, method: Method, path: &str, token: &str, body: &impl Serialize) -> Result<T, Trouble> {
        let request = self.http.request(method, format!("{}/api/{path}", self.url)).bearer_auth(token).json(body);
        // Matching a big pack against the mod platforms takes a while.
        let reply = request.timeout(Duration::from_secs(120)).send().await?;
        let status = reply.status();
        let content = reply.bytes().await?;
        if !status.is_success() {
            let problem = serde_json::from_slice::<Problem>(&content).map(|problem| problem.error).unwrap_or_default();
            tracing::warn!("{path}: the server answered {status} {problem}");
            return Err(match status {
                StatusCode::UNAUTHORIZED => Trouble::Session,
                StatusCode::FORBIDDEN => Trouble::NotAllowed,
                StatusCode::NOT_FOUND => Trouble::NotFound,
                StatusCode::PAYLOAD_TOO_LARGE => Trouble::Full,
                StatusCode::TOO_MANY_REQUESTS => Trouble::TooManyAttempts,
                StatusCode::BAD_GATEWAY => Trouble::Service,
                _ => Trouble::ServerDown,
            });
        }
        let content = if content.is_empty() { b"null" } else { &content[..] };
        serde_json::from_slice(content).map_err(|error| {
            tracing::warn!("{path}: {error}");
            Trouble::ServerDown
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(folder: &Path) -> Draft {
        Draft {
            code: "AAAA-AAAA".into(),
            folder: folder.into(),
            minecraft: " 1.21.1".into(),
            loader: Loader::Fabric,
            loader_version: "0.16.14".into(),
            entries: entries(folder, None).unwrap(),
            extras: vec![],
            may_share: vec!["mods/a.jar".into()],
        }
    }

    #[test]
    fn a_pack_holds_only_what_was_chosen() {
        let temp = tempfile::tempdir().unwrap();
        for (path, text) in [("mods/a.jar", "a"), ("config/deep/b.toml", "bb"), ("logs/latest.log", "secret"), ("options.txt", "x")] {
            let target = temp.path().join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
        }
        let mut draft = draft(temp.path());
        draft.entries.iter_mut().find(|entry| entry.name == "mods").unwrap().rule = Rule::Locked(LockMode::Refuse);
        draft.extras = vec![Extra { option: PackOption { id: "a".into(), name: "A".into(), default: true }, path: "mods/a.jar".into() }];
        let (publish, sources) = scan(&draft).unwrap();
        let paths: Vec<_> = publish.pack.files.iter().map(|file| (file.path.as_str(), file.size, file.option.is_some())).collect();
        assert_eq!(paths, [("config/deep/b.toml", 2, false), ("mods/a.jar", 1, true)]);
        assert_eq!(sources["mods/a.jar"], temp.path().join("mods/a.jar"));
        assert_eq!(publish.may_redistribute, [publish.pack.files[1].sha256.clone()]);
        // The next version starts from the same rules.
        assert_eq!(entries(temp.path(), Some(&publish.pack)).unwrap(), draft.entries);

        assert_eq!(extras(temp.path(), &publish.pack), draft.extras);

        draft.extras[0].path = "mods/gone.jar".into();
        assert!(matches!(scan(&draft), Err(Trouble::Local(_))));
        draft.extras.clear();
        draft.minecraft = "latest release".into();
        assert!(matches!(scan(&draft), Err(Trouble::Local(_))));
    }

    #[test]
    fn an_extra_follows_its_file_to_a_new_version() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("mods")).unwrap();
        for name in ["sodium-fabric-0.7.0+mc1.21.1.jar", "sodium-extra-0.6.jar", "Xaeros_Minimap_24.7_Fabric.jar", "two-1.jar", "two-2.jar"] {
            std::fs::write(temp.path().join("mods").join(name), "").unwrap();
        }
        for (old, new) in [
            ("mods/sodium-fabric-0.6.13+mc1.21.1.jar", "mods/sodium-fabric-0.7.0+mc1.21.1.jar"),
            ("mods/Xaeros_Minimap_24.6_Fabric.jar", "mods/Xaeros_Minimap_24.7_Fabric.jar"),
            // Several candidates, or none: the organiser decides.
            ("mods/two-0.jar", "mods/two-0.jar"),
            ("mods/gone-1.jar", "mods/gone-1.jar"),
        ] {
            assert_eq!(follow(temp.path(), old), new);
        }
    }

    #[test]
    fn versions_come_from_the_launcher_that_made_the_folder() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("minecraft");
        std::fs::create_dir(&game).unwrap();
        let found = |minecraft: &str, loader, loader_version: &str| {
            Some(Versions { minecraft: minecraft.into(), loader, loader_version: loader_version.into() })
        };
        assert_eq!(versions(&game), None);
        let curseforge = r#"{"gameVersion":"1.21.1","baseModLoader":{"name":"fabric-0.16.14-1.21.1"}}"#;
        std::fs::write(game.join("minecraftinstance.json"), curseforge).unwrap();
        assert_eq!(versions(&game), found("1.21.1", Loader::Fabric, "0.16.14"));
        let prism = r#"{"components":[{"uid":"org.lwjgl3","version":"3.3"},{"uid":"net.minecraft","version":"1.21.1"},{"uid":"net.neoforged","version":"21.1.90"}]}"#;
        std::fs::write(temp.path().join("mmc-pack.json"), prism).unwrap();
        assert_eq!(versions(&game), found("1.21.1", Loader::NeoForge, "21.1.90"));
        assert_eq!(game_folder(temp.path().into()), game);
        assert_eq!(game_folder(game.clone()), game);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("mods")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", temp.path().join("mods/a.jar")).unwrap();
        assert!(matches!(scan(&draft(temp.path())), Err(Trouble::Local(_))));
    }
}
