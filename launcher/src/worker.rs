//! Background thread that signs in, installs and starts the game.
//! The window sends it [`Command`]s and draws the [`State`]s it answers with.

use lighty_launcher::auth::SecretString;
use lighty_launcher::event::EventReceiveError;
use lighty_launcher::prelude::*;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::token;

/// The Azure application id. Public by design: it identifies the app and grants nothing.
const CLIENT_ID: &str = "35c908dc-fd4e-4ac7-8473-ea782414fc84";

#[derive(Debug, Clone, Copy)]
pub enum Command {
    SignIn,
    SignOut,
    Play(Pack),
}

/// Hard-coded packs for the proof; events replace them.
#[derive(Debug, Clone, Copy)]
pub enum Pack {
    Vanilla,
    Fabric,
}

#[derive(Debug, Clone)]
pub enum State {
    Working(String),
    SignedOut { error: Option<String> },
    EnterCode { code: String, url: String },
    Ready { player: String, notice: Option<String> },
    Installing { done: u64, total: u64 },
    Running,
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
    let mut profile = None;

    show(State::Working("Signing in…".into()));
    match restore_session().await {
        Ok(Some((restored, notice))) => {
            show(ready(&restored, notice));
            profile = Some(restored);
        }
        Ok(None) => show(State::SignedOut { error: None }),
        Err(error) => show(State::SignedOut { error: Some(error.to_string()) }),
    }

    while let Some(command) = commands.recv().await {
        match (command, &profile) {
            (Command::SignIn, _) => {
                show(State::Working("Contacting Microsoft…".into()));
                match sign_in(&states).await {
                    Ok((signed_in, notice)) => {
                        show(ready(&signed_in, notice));
                        profile = Some(signed_in);
                    }
                    Err(error) => show(State::SignedOut { error: Some(error.to_string()) }),
                }
            }
            (Command::SignOut, _) => {
                profile = None;
                let error = keyring_task(token::clear)
                    .await
                    .err()
                    .map(|error| format!("The saved login could not be removed: {error}"));
                show(State::SignedOut { error });
            }
            (Command::Play(pack), Some(player)) => {
                show(State::Working("Preparing the game…".into()));
                let notice = play(pack, player, &states).await.err().map(|error| error.to_string());
                show(ready(player, notice));
            }
            (Command::Play(_), None) => show(State::SignedOut { error: None }),
        }
    }
}

fn ready(profile: &UserProfile, notice: Option<String>) -> State {
    State::Ready { player: profile.username.clone(), notice }
}

async fn restore_session() -> anyhow::Result<Option<(UserProfile, Option<String>)>> {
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
        Err(error) => Err(error.into()),
    }
}

async fn sign_in(states: &UnboundedSender<State>) -> anyhow::Result<(UserProfile, Option<String>)> {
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
    Some(format!("You will have to sign in again next time: no system keyring is available ({error})."))
}

/// The keyring blocks, sometimes on an unlock prompt.
async fn keyring_task<T: Send + 'static>(
    task: impl FnOnce() -> Result<T, keyring::Error> + Send + 'static,
) -> anyhow::Result<T> {
    Ok(tokio::task::spawn_blocking(task).await??)
}

async fn play(pack: Pack, profile: &UserProfile, states: &UnboundedSender<State>) -> anyhow::Result<()> {
    let mut instance = match pack {
        Pack::Vanilla => VersionBuilder::new("proof-vanilla", Loader::Vanilla, "", "1.21.1"),
        Pack::Fabric => VersionBuilder::new("proof-fabric", Loader::Fabric, "0.20.1", "1.21.1"),
    };
    let mut events = EVENT_BUS.subscribe();
    let (mut done, mut total) = (0, 0);
    let launch = instance.launch(profile, JavaDistribution::Temurin).with_event_bus(&EVENT_BUS).run();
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
                    drop(states.send(State::Installing { done, total }));
                }
                Ok(Event::InstanceExited(exit)) => {
                    return match exit.exit_code {
                        Some(0) | None => Ok(()),
                        Some(code) => Err(anyhow::anyhow!("Minecraft stopped unexpectedly (code {code}).")),
                    };
                }
                Ok(_) | Err(EventReceiveError::Lagged { .. }) => {}
                Err(error) => return Err(error.into()),
            },
        }
    }
}
