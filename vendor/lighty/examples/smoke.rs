//! Installs and starts one instance without an account, to test the pipeline:
//! `cargo run --example smoke --features all-loaders,events,tracing,dev-offline -- fabric 0.16.9 1.21.1`
use lighty_launcher::{event::EventReceiveError, prelude::*};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [loader, loader_version, minecraft] = args.as_slice() else {
        anyhow::bail!("usage: smoke <loader> <loader version, or - for vanilla> <minecraft version>");
    };
    let (kind, loader_version) = match loader.as_str() {
        "vanilla" => (Loader::Vanilla, ""),
        "fabric" => (Loader::Fabric, loader_version.as_str()),
        "quilt" => (Loader::Quilt, loader_version.as_str()),
        "forge" => (Loader::Forge, loader_version.as_str()),
        "neoforge" => (Loader::NeoForge, loader_version.as_str()),
        other => anyhow::bail!("unknown loader {other}"),
    };
    AppState::init("EchoLauncherSmoke")?;
    let profile = UserProfile::offline("Smoke", "00000000-0000-0000-0000-000000000000");
    let mut instance = VersionBuilder::new(&format!("{loader}-{minecraft}"), kind, loader_version, minecraft);
    let mut events = EVENT_BUS.subscribe();
    instance.launch(&profile, JavaDistribution::Temurin).with_event_bus(&EVENT_BUS).run().await?;
    loop {
        match events.next().await {
            Ok(Event::ConsoleOutput(line)) => println!("{}", line.line),
            // The window is up: leave it time to load the mods, then close it.
            Ok(Event::InstanceWindowAppeared(window)) => {
                println!("WINDOW detected={}", window.detected);
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                instance.close_instance(window.pid).await?;
            }
            Ok(Event::InstanceExited(exit)) => {
                println!("EXIT {:?}", exit.exit_code);
                return Ok(());
            }
            Ok(_) | Err(EventReceiveError::Lagged { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }
}
