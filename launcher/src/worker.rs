//! Background thread that signs in, joins events, installs and starts the game.
//! The window sends it [`Command`]s and draws the [`State`]s it answers with.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use echo_shared::api::{EventInfo, ManagedEvent, normalize_code};
use echo_shared::{Pack, PackError, PackFile, PackOption, api::Event as EchoEvent};
use futures_util::future::join_all;
use lighty_launcher::auth::SecretString;
use lighty_launcher::event::EventReceiveError;
use lighty_launcher::prelude::*;
use rust_i18n::t;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::events::{Joined, Library, NoEvent, Server, Status, download_size, join_argument, minecraft_name};
use crate::publish::{self, Draft, Trouble};
use crate::sync::Outcome;
use crate::token;

/// The Azure application id. Public by design: it identifies the app and grants nothing.
const CLIENT_ID: &str = "35c908dc-fd4e-4ac7-8473-ea782414fc84";

#[derive(Debug, Clone)]
pub enum Command {
    SignIn,
    SignOut,
    Join(String),
    /// `repair` is the player's consent to lose their changes to locked folders.
    Play { code: String, repair: bool },
    /// Switches an extra of a pack on or off.
    Choose { code: String, option: String, on: bool },
    /// `None` leaves the choice to the organiser.
    SetMemory { code: String, memory_mb: Option<u32> },
    /// Deletes the event from this computer.
    Remove(String),
    Home,
    Organise(Task),
}

/// What an organiser asks of the server.
#[derive(Debug, Clone)]
pub enum Task {
    List,
    Open(String),
    /// Without a code, creates the event. `banner` is a new picture on this computer.
    Save { code: Option<String>, info: EventInfo, banner: Option<PathBuf> },
    Publish(Draft),
    Restore { code: String, version: u64 },
    SetClosed { code: String, closed: bool },
    SetOrganiser { code: String, name: String, member: bool },
}

/// What organisers see.
#[derive(Debug, Clone, Default)]
pub struct Organised {
    pub events: Vec<ManagedEvent>,
    pub open: Option<Open>,
    pub error: Option<String>,
    /// Paths the organiser must confirm they may share.
    pub blocked: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Open {
    pub code: String,
    /// The version players get.
    pub pack: Option<Pack>,
    /// The game folder published from this computer last time.
    pub folder: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub enum State {
    Working(String),
    SignedOut { error: Option<String> },
    EnterCode { code: String, url: String },
    Home(Overview),
    Progress { title: String, done: u64, total: u64 },
    Organise(Organised),
    Running,
}

#[derive(Debug, Clone, Default)]
pub struct Overview {
    pub player: String,
    pub events: Vec<Row>,
    /// Why the code typed last did not work.
    pub code_error: Option<String>,
    /// What went wrong with anything else.
    pub notice: Option<String>,
    pub restore: Option<Restore>,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub code: String,
    pub info: EventInfo,
    pub organiser: String,
    pub status: Status,
    pub installed: bool,
    /// Memory the player chose for the game.
    pub memory_mb: Option<u32>,
    /// The extras, and whether they are on.
    pub options: Vec<(PackOption, bool)>,
    /// The picture, once downloaded.
    pub banner: Option<PathBuf>,
}

/// Files the player changed although the event forbids it.
#[derive(Debug, Clone)]
pub struct Restore {
    pub code: String,
    pub files: Vec<String>,
}

pub fn start() -> (UnboundedSender<Command>, UnboundedReceiver<State>) {
    let (command_tx, command_rx) = unbounded_channel();
    let (state_tx, state_rx) = unbounded_channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().expect("start the background runtime");
        runtime.block_on(run(command_rx, state_tx));
    });
    (command_tx, state_rx)
}

async fn run(mut commands: UnboundedReceiver<Command>, states: UnboundedSender<State>) {
    let show = |state| drop(states.send(state));
    let server = match Server::new() {
        Ok(server) => server,
        Err(error) => return show(State::SignedOut { error: Some(explain("sign_in_failed", &error)) }),
    };
    let mut desk = Desk { states: states.clone(), server, library: Library::open(AppState::data_dir()), profile: None, token: None, managed: vec![] };

    if cfg!(windows) && !cfg!(debug_assertions) {
        tokio::spawn(async {
            if let Err(error) = crate::update::download(AppState::data_dir().join("update")).await {
                tracing::warn!("looking for an update: {error:#}");
            }
        });
    }
    show(State::Working(t!("signing_in").into()));
    // To see the screens without an account. There is no profile, so Play installs but starts nothing.
    let skip = cfg!(debug_assertions) && std::env::var_os("ECHO_SKIP_SIGN_IN").is_some();
    let session = if skip { Ok(None) } else { restore_session().await };
    match session {
        _ if skip => desk.welcome(None).await,
        Ok(Some((restored, notice))) => {
            desk.profile = Some(restored);
            desk.welcome(notice).await;
        }
        Ok(None) => show(State::SignedOut { error: None }),
        Err(error) => show(State::SignedOut { error: Some(sign_in_error(&error)) }),
    }

    while let Some(command) = commands.recv().await {
        match command {
            Command::SignIn => {
                show(State::Working(t!("signing_in").into()));
                match sign_in(&states).await {
                    Ok((signed_in, notice)) => {
                        desk.profile = Some(signed_in);
                        desk.welcome(notice).await;
                    }
                    Err(error) => show(State::SignedOut { error: Some(sign_in_error(&error)) }),
                }
            }
            Command::SignOut => {
                (desk.profile, desk.token) = (None, None);
                let error = keyring_task(token::clear)
                    .await
                    .err()
                    .map(|error| explain("login_not_removed", &error));
                show(State::SignedOut { error });
            }
            Command::Join(typed) => {
                let code_error = desk.join(&typed).await.err().map(|reason| no_event(&reason));
                desk.home_with_banners(Overview { code_error, ..Default::default() }).await;
            }
            Command::Choose { code, option, on } => {
                desk.library.choose(&code, option, on);
                desk.save();
                desk.home(Overview::default());
            }
            Command::Home => desk.home(Overview::default()),
            Command::Organise(task) => desk.organise(task).await,
            Command::SetMemory { code, memory_mb } => {
                desk.library.set_memory(&code, memory_mb);
                desk.save();
                desk.home(Overview::default());
            }
            Command::Remove(code) => {
                let notice = desk.library.remove(&code).err().map(|error| explain("not_removed", &error));
                desk.home(Overview { notice, ..Default::default() });
            }
            Command::Play { code, repair } => {
                show(State::Working(t!("preparing").into()));
                let overview = match desk.play(&code, repair).await {
                    Ok(Played::Done) => Overview::default(),
                    Ok(Played::Crashed(status)) => {
                        Overview { notice: Some(explain("crashed", &format!("exit code {status}"))), ..Default::default() }
                    }
                    Ok(Played::Refused(files)) => Overview { restore: Some(Restore { code, files }), ..Default::default() },
                    Err(error) => Overview { notice: Some(play_error(&error)), ..Default::default() },
                };
                desk.home(overview);
            }
        }
    }
}

enum Played {
    Done,
    Crashed(i32),
    /// The event forbids these changes.
    Refused(Vec<String>),
}

struct Desk {
    states: UnboundedSender<State>,
    server: Server,
    library: Library,
    profile: Option<UserProfile>,
    /// Lets an organiser talk to the server, until it expires.
    token: Option<String>,
    managed: Vec<ManagedEvent>,
}

impl Desk {
    fn show(&self, state: State) {
        drop(self.states.send(state));
    }

    /// Shows the home screen, with the player and events added to `overview`.
    fn home(&self, overview: Overview) {
        let row = |joined: &Joined| {
            let EchoEvent { code, info, organiser, pack } = &joined.event;
            let on = joined.options();
            let options = pack.iter().flat_map(|pack| &pack.options);
            let installed = self.library.instance(code).installed_pack().unwrap_or_else(|error| {
                tracing::warn!("{code}: {error:#}");
                None
            });
            Row {
                code: code.clone(),
                info: info.clone(),
                organiser: organiser.clone(),
                status: joined.status(installed.as_ref()),
                installed: installed.is_some(),
                memory_mb: joined.memory_mb,
                options: options.map(|option| (option.clone(), on.contains(&option.id))).collect(),
                banner: self.library.banner(&joined.event).filter(|path| path.exists()),
            }
        };
        let player = self.profile.as_ref().map_or("Player".into(), |profile| profile.username.clone());
        self.show(State::Home(Overview { player, events: self.library.joined.iter().map(row).collect(), ..overview }));
    }

    /// Shows the home screen at once, then again with what changed on the server.
    async fn welcome(&mut self, notice: Option<String>) {
        self.home(Overview { notice: notice.clone(), ..Default::default() });
        if self.library.joined.is_empty() {
            return;
        }
        let codes: Vec<String> = self.library.joined.iter().map(|joined| joined.event.code.clone()).collect();
        let found = join_all(codes.iter().map(|code| self.server.look_up(code))).await;
        for (code, found) in codes.iter().zip(found) {
            self.update(code, found);
        }
        self.save();
        self.library.tidy();
        self.home_with_banners(Overview { notice, ..Default::default() }).await;
    }

    /// Shows the home screen, then again if a picture arrived. An event without its picture still works.
    async fn home_with_banners(&self, overview: Overview) {
        self.home(overview.clone());
        let missing = self.library.joined.iter().filter_map(|joined| {
            let path = self.library.banner(&joined.event).filter(|path| !path.exists())?;
            Some(async move {
                let sha256 = joined.event.info.banner.as_deref().unwrap_or_default();
                let result = self.server.banner(sha256, &path).await;
                result.inspect_err(|error| tracing::warn!("the banner of {}: {error:#}", joined.event.code)).is_ok()
            })
        });
        let fetched = tokio::time::timeout(Duration::from_secs(20), join_all(missing)).await;
        if fetched.is_ok_and(|fetched| fetched.contains(&true)) {
            self.home(overview);
        }
    }

    /// Without an answer, what was known of the event stays.
    fn update(&mut self, code: &str, found: Result<EchoEvent, NoEvent>) {
        match found {
            Ok(event) => self.library.remember(event),
            Err(NoEvent::Unknown | NoEvent::Closed) => self.library.close(code),
            Err(_) => {}
        }
    }

    fn save(&self) {
        if let Err(error) = self.library.save() {
            tracing::warn!("the list of events could not be saved: {error:#}");
        }
    }

    async fn join(&mut self, typed: &str) -> Result<(), NoEvent> {
        let code = normalize_code(typed).ok_or(NoEvent::Unknown)?;
        let event = self.server.look_up(&code).await?;
        self.library.remember(event);
        self.save();
        Ok(())
    }

    async fn organise(&mut self, task: Task) {
        let arriving = matches!(task, Task::List);
        let mut organised = Organised::default();
        let mut code = None;
        if let Err(trouble) = self.run_task(task, &mut code, &mut organised.blocked).await {
            if arriving {
                return self.home(Overview { notice: Some(trouble.message()), ..Default::default() });
            }
            organised.error = Some(trouble.message());
        }
        if let Some(code) = code {
            let pack = self.server.look_up(&code).await.ok().and_then(|event| event.pack);
            let folder = self.folders().remove(&code).filter(|folder| folder.is_dir());
            organised.open = Some(Open { code, pack, folder });
        }
        organised.events = self.managed.clone();
        self.show(State::Organise(organised));
    }

    /// `code` becomes the event the task was about, even if the task fails.
    async fn run_task(&mut self, task: Task, code: &mut Option<String>, blocked: &mut Vec<String>) -> Result<(), Trouble> {
        *code = match &task {
            Task::List => None,
            Task::Save { code, .. } => code.clone(),
            Task::Publish(draft) => Some(draft.code.clone()),
            Task::Open(code) | Task::Restore { code, .. } | Task::SetClosed { code, .. } | Task::SetOrganiser { code, .. } => {
                Some(code.clone())
            }
        };
        if self.token.is_some() {
            match self.try_task(&task, code, blocked).await {
                Err(Trouble::Session) => {}
                result => return result,
            }
        }
        self.show(State::Working(t!("signing_in").into()));
        let test_token = std::env::var("ECHO_ORGANISER_TOKEN").ok().filter(|_| cfg!(debug_assertions));
        self.token = Some(match (test_token, &self.profile) {
            (Some(token), _) => token,
            (None, Some(profile)) => self.server.log_in(profile).await?,
            (None, None) => return Err(Trouble::Unconfirmed),
        });
        self.try_task(&task, code, blocked).await
    }

    async fn try_task(&mut self, task: &Task, code: &mut Option<String>, blocked: &mut Vec<String>) -> Result<(), Trouble> {
        let (server, token) = (&self.server, self.token.as_deref().unwrap_or_default());
        match task {
            Task::List | Task::Open(_) => {}
            Task::Save { info, banner, .. } => {
                let mut info = info.clone();
                // A picture can only be sent to an event that exists.
                if code.is_none() {
                    *code = Some(server.save_event(token, None, &info).await?);
                    self.managed = server.managed(token).await?;
                }
                if let (Some(banner), Some(code)) = (banner, &code) {
                    info.banner = Some(server.upload_banner(token, code, banner).await?);
                }
                server.save_event(token, code.clone(), &info).await?;
            }
            Task::Publish(draft) => {
                self.show(State::Working(t!("checking_files").into()));
                let mut folders = self.folders();
                folders.insert(draft.code.clone(), draft.folder.clone());
                let saved = std::fs::create_dir_all(AppState::data_dir())
                    .and_then(|()| std::fs::write(self.folders_file(), serde_json::to_vec(&folders)?));
                if let Err(error) = saved {
                    tracing::warn!("the folder could not be remembered: {error}");
                }
                let sent = |done, total| self.show(State::Progress { title: t!("publishing").into(), done, total });
                if let publish::Outcome::Blocked(paths) = server.publish(token, draft, sent).await? {
                    *blocked = paths;
                }
            }
            Task::Restore { code, version } => server.restore(token, code, *version).await?,
            Task::SetClosed { code, closed } => server.set_closed(token, code, *closed).await?,
            Task::SetOrganiser { code, name, member } => server.set_organiser(token, code, name, *member).await?,
        }
        self.managed = server.managed(token).await?;
        Ok(())
    }

    fn folders_file(&self) -> PathBuf {
        AppState::data_dir().join("folders.json")
    }

    /// Where each event was last published from, by code.
    fn folders(&self) -> BTreeMap<String, PathBuf> {
        std::fs::read(self.folders_file()).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    /// Brings the event up to date, then runs the game until the player leaves it.
    async fn play(&mut self, code: &str, repair: bool) -> anyhow::Result<Played> {
        let found = self.server.look_up(code).await;
        self.update(code, found);
        self.save();
        let Some(joined) = self.library.find(code).filter(|joined| !joined.closed) else { return Ok(Played::Done) };
        let (event, options) = (&joined.event, joined.options());
        let Some(pack) = &event.pack else { return Ok(Played::Done) };

        let instance = self.library.instance(code);
        let installed = instance.installed_pack()?;
        let (done, total) = (AtomicU64::new(0), download_size(pack, &options, installed.as_ref()));
        let received = |bytes| {
            let done = done.fetch_add(bytes, Ordering::Relaxed) + bytes;
            // Repairing files can take more than the update alone.
            self.show(State::Progress { title: t!("installing").into(), done, total: total.max(done) });
        };
        let (server, received) = (&self.server, &received);
        let fetch = |file: PackFile, target: PathBuf| async move { server.download(&file, &target, received).await };
        if let Outcome::Refused(files) = instance.sync(pack, &options, repair, fetch).await? {
            return Ok(Played::Refused(files));
        }
        if installed.is_none() {
            self.server.count_install(code).await;
        }
        let Some(profile) = &self.profile else { return Ok(Played::Done) };
        self.show(State::Working(t!("preparing").into()));
        Ok(match run_game(joined, pack, instance.game_dir(), self.library.minecraft(pack), profile, &self.states).await? {
            Some(0) | None => Played::Done,
            Some(status) => Played::Crashed(status),
        })
    }
}

fn no_event(reason: &NoEvent) -> String {
    t!(match reason {
        NoEvent::Unknown => "unknown_code",
        NoEvent::Closed => "event_closed",
        NoEvent::TooManyAttempts => "too_many_attempts",
        NoEvent::ServerDown => "server_down",
        NoEvent::NoConnection => "no_connection",
    })
    .into()
}

fn play_error(error: &anyhow::Error) -> String {
    let full = |cause: &(dyn std::error::Error + 'static)| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|error| error.kind() == std::io::ErrorKind::StorageFull)
    };
    let message = if error.chain().any(full) {
        "disk_full"
    } else if error.chain().any(|cause| cause.is::<reqwest::Error>()) {
        "no_connection"
    } else if matches!(error.downcast_ref(), Some(PackError::Format(_))) {
        "old_launcher"
    } else {
        "launch_failed"
    };
    explain(message, error)
}

/// The message to show. The cause only helps us, so it goes to the log.
fn explain(message: &str, cause: &dyn std::fmt::Display) -> String {
    tracing::warn!("{message}: {cause:#}");
    t!(message).into()
}

fn sign_in_error(error: &AuthError) -> String {
    let message = match error {
        AuthError::Network(_) | AuthError::Timeout => "no_connection",
        AuthError::MinecraftNotOwned => "not_owned",
        AuthError::NoXboxProfile => "no_xbox_profile",
        AuthError::ChildAccount => "child_account",
        AuthError::XboxLiveUnavailable => "xbox_unavailable",
        AuthError::DeviceCodeExpired => "code_expired",
        _ => "sign_in_failed",
    };
    explain(message, error)
}

async fn restore_session() -> Result<Option<(UserProfile, Option<String>)>, AuthError> {
    // No keyring means no saved login, which is not an error at startup.
    let Ok(Some(refresh_token)) = keyring_task(token::load).await else { return Ok(None) };
    match MicrosoftAuth::new(CLIENT_ID).authenticate_with_refresh_token(&refresh_token, None).await {
        Ok(profile) => {
            let notice = remember(&profile).await;
            Ok(Some((profile, notice)))
        }
        // Expired or revoked. Any other failure keeps the token for the next try.
        Err(AuthError::InvalidToken) => {
            let _ = keyring_task(token::clear).await;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

async fn sign_in(states: &UnboundedSender<State>) -> Result<(UserProfile, Option<String>), AuthError> {
    let mut auth = MicrosoftAuth::new(CLIENT_ID);
    let states = states.clone();
    auth.set_device_code_callback(move |code, url| {
        drop(states.send(State::EnterCode { code: code.into(), url: url.into() }));
    });
    let profile = auth.authenticate(None).await?;
    let notice = remember(&profile).await;
    Ok((profile, notice))
}

/// Saves the refresh token, which Microsoft replaces at every login.
/// Without a keyring the login simply lasts until the launcher closes.
async fn remember(profile: &UserProfile) -> Option<String> {
    let AuthProvider::Microsoft { refresh_token: Some(refresh_token), .. } = &profile.provider else { return None };
    let refresh_token: SecretString = refresh_token.clone();
    let error = keyring_task(move || token::save(&refresh_token)).await.err()?;
    Some(explain("login_not_saved", &error))
}

/// The keyring blocks, sometimes on an unlock prompt.
async fn keyring_task<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, keyring::Error> + Send + 'static,
) -> anyhow::Result<T> {
    Ok(tokio::task::spawn_blocking(task).await??)
}

/// How the game library names a version.
pub fn version(minecraft: &str, loader: echo_shared::Loader, loader_version: &str) -> VersionBuilder<Loader> {
    // Also what the library caches the version under.
    let name = minecraft_name(minecraft, loader, loader_version);
    let loader = match loader {
        echo_shared::Loader::Vanilla => Loader::Vanilla,
        echo_shared::Loader::Fabric => Loader::Fabric,
        echo_shared::Loader::Quilt => Loader::Quilt,
        echo_shared::Loader::Forge => Loader::Forge,
        echo_shared::Loader::NeoForge => Loader::NeoForge,
    };
    VersionBuilder::new(&name, loader, loader_version, minecraft)
}

/// Returns the game's exit code.
async fn run_game(
    joined: &Joined,
    pack: &Pack,
    game_dir: PathBuf,
    minecraft: PathBuf,
    profile: &UserProfile,
    states: &UnboundedSender<State>,
) -> anyhow::Result<Option<i32>> {
    let mut instance = version(&pack.minecraft, pack.loader, &pack.loader_version);
    instance.game_dirs = minecraft;
    instance.runtime_dir = game_dir;
    let mut events = EVENT_BUS.subscribe();
    let (mut done, mut total) = (0, 0);
    let mut arguments = instance.launch(profile, JavaDistribution::Temurin).with_event_bus(&EVENT_BUS).with_arguments();
    for (name, value) in join_argument(&pack.minecraft, &joined.event.info.address) {
        arguments = arguments.set(name, value);
    }
    let mut options = arguments.done().with_jvm_options();
    if let Some(memory) = joined.memory_mb.or(joined.event.info.memory_mb) {
        options = options.set("Xmx", format!("{memory}M"));
    }
    let launch = options.done().run();
    tokio::pin!(launch);
    let mut launched = false;
    loop {
        tokio::select! {
            result = &mut launch, if !launched => {
                result?;
                launched = true;
                drop(states.send(State::Running));
            }
            event = events.next() => match event {
                Ok(Event::Launch(LaunchEvent::InstallStarted { total_bytes, .. })) => total = total_bytes,
                Ok(Event::Launch(LaunchEvent::InstallProgress { bytes })) => {
                    done += bytes;
                    drop(states.send(State::Progress { title: t!("installing").into(), done, total }));
                }
                Ok(Event::InstanceExited(exit)) => return Ok(exit.exit_code),
                Ok(_) | Err(EventReceiveError::Lagged { .. }) => {}
                Err(error) => return Err(error.into()),
            },
        }
    }
}
