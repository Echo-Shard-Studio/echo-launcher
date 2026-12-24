//! The Echo Launcher server: events, their packs, and the files no mod platform hosts.

mod api;
mod sources;
mod storage;
mod store;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context as _, bail};

const USAGE: &str = "usage: echo-server serve | allow <Minecraft name> | disallow <Minecraft name> | allowed | check-storage";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt().init();
    let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let store = store::Store::open(&PathBuf::from(var("ECHO_DATA").unwrap_or_else(|| "data".into())))?;
    let upstream = sources::Upstream::new(var("CURSEFORGE_API_KEY"))?;

    let storage = || {
        let need = |name: &str| var(name).with_context(|| format!("set {name}"));
        storage::Storage::new(&need("R2_ENDPOINT")?, need("R2_BUCKET")?, need("R2_ACCESS_KEY_ID")?, need("R2_SECRET_ACCESS_KEY")?)
    };

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["serve"] => {
            if !upstream.has_curseforge() {
                tracing::warn!("CURSEFORGE_API_KEY is not set: CurseForge mods will be hosted here like personal files");
            }
            let config = api::Config {
                public_url: var("ECHO_PUBLIC_URL").context("set ECHO_PUBLIC_URL, such as https://echolauncher.fluff.games")?,
                address_header: match var("ECHO_ADDRESS_HEADER") {
                    Some(name) => Some(name.parse().context("ECHO_ADDRESS_HEADER must be a header name")?),
                    None => None,
                },
                event_quota: match var("ECHO_EVENT_QUOTA_MB") {
                    Some(megabytes) => megabytes.parse::<u64>().context("ECHO_EVENT_QUOTA_MB must be a number")? << 20,
                    None => 2 << 30,
                },
            };
            let address = var("ECHO_LISTEN").unwrap_or_else(|| "0.0.0.0:8080".into());
            let listener = tokio::net::TcpListener::bind(&address).await?;
            tracing::info!("listening on {address}");
            let app = api::router(store, upstream, storage()?, config).into_make_service_with_connect_info::<SocketAddr>();
            axum::serve(listener, app).with_graceful_shutdown(stop_requested()).await?;
        }
        ["check-storage"] => {
            storage()?.check().await?;
            println!("the R2 bucket works");
        }
        ["allow", name] => {
            let account = upstream.account(name).await?.with_context(|| format!("no Minecraft account is named {name}"))?;
            store.allow(&account)?;
            println!("{} ({}) can now create events", account.name, account.id);
        }
        ["disallow", name] => {
            if !store.disallow(name)? {
                bail!("{name} is not on the list");
            }
            println!("{name} can no longer create or update events; existing events stay online");
        }
        ["allowed"] => store.allowed()?.iter().for_each(|account| println!("{} ({})", account.name, account.id)),
        _ => bail!(USAGE),
    }
    Ok(())
}

async fn stop_requested() {
    let interrupt = async { drop(tokio::signal::ctrl_c().await) };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => drop(signal.recv().await),
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { () = interrupt => {}, () = terminate => {} }
}
