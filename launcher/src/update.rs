//! Updates of the launcher itself: downloaded quietly, installed the next time it opens.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, ensure};
use echo_shared::{PackFile, is_hash, sha256_file};
use serde::Deserialize;

use crate::events::Server;

const LATEST: &str = "https://api.github.com/repos/Echo-Shard-Studio/echo-launcher/releases/latest";
const INSTALLER: &str = "EchoLauncher-Setup.exe";
const MAX_SIZE: u64 = 500 << 20;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

/// `v1.2.3` as numbers that compare.
fn number(version: &str) -> Option<[u32; 3]> {
    let parts: Vec<u32> = version.trim_start_matches('v').split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}

fn is_newer(version: &str) -> bool {
    number(version) > number(env!("CARGO_PKG_VERSION"))
}

/// The installer of `release`, if it is newer than this launcher.
fn installer(release: Release) -> anyhow::Result<Option<PackFile>> {
    if !is_newer(&release.tag_name) {
        return Ok(None);
    }
    let asset = release.assets.into_iter().find(|asset| asset.name == INSTALLER).context("the release has no installer")?;
    let sha256 = asset.digest.as_deref().and_then(|digest| digest.strip_prefix("sha256:")).context("the installer has no hash")?.to_owned();
    ensure!(is_hash(&sha256, 64) && asset.size <= MAX_SIZE, "the release describes its installer badly");
    Ok(Some(PackFile { path: INSTALLER.into(), url: asset.browser_download_url, size: asset.size, sha256, option: None }))
}

/// Downloads the newest version, if there is one, for `install` to find.
pub async fn download(folder: PathBuf) -> anyhow::Result<()> {
    let server = Server::new()?;
    let reply = server.http.get(LATEST).header("User-Agent", "EchoLauncher").send().await?;
    if reply.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(());
    }
    let release: Release = reply.error_for_status()?.json().await?;
    let version = release.tag_name.clone();
    let Some(file) = installer(release)? else { return Ok(()) };
    let target = folder.join(format!("{version}.exe"));
    if target.exists() {
        return Ok(());
    }
    tokio::fs::create_dir_all(&folder).await?;
    let part = folder.join("part");
    server.download(&file, &part, |_| ()).await?;
    ensure!(sha256_file(&part)? == file.sha256, "the installer arrived damaged");
    tokio::fs::rename(part, target).await?;
    tracing::info!("{version} will be installed the next time the launcher opens");
    Ok(())
}

/// The newest installer waiting in `folder`. Everything else there is deleted.
fn waiting(folder: &Path) -> Option<PathBuf> {
    let version = |path: &Path| path.file_stem().and_then(|stem| number(stem.to_str()?));
    let files: Vec<PathBuf> = std::fs::read_dir(folder).ok()?.flatten().map(|entry| entry.path()).collect();
    let newer = files.iter().filter(|path| path.extension().is_some_and(|extension| extension == "exe") && version(path) > number(env!("CARGO_PKG_VERSION")));
    let newest = newer.max_by_key(|path| version(path)).cloned();
    for file in files.iter().filter(|file| Some(*file) != newest.as_ref()) {
        let _ = std::fs::remove_file(file);
    }
    newest
}

/// Starts the installer that `download` left, which opens the launcher again. True if this one should close.
pub fn install(folder: &Path) -> bool {
    let Some(waiting) = waiting(folder) else { return false };
    // Under another name, a failed installer is tried once, not each time.
    let installer = folder.join("installing.exe");
    let started = std::fs::rename(&waiting, &installer).and_then(|()| Command::new(&installer).arg("/S").spawn());
    if let Err(error) = &started {
        tracing::warn!("installing {}: {error}", waiting.display());
    }
    started.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, digest: Option<&str>) -> Release {
        let asset = Asset { name: INSTALLER.into(), size: 9, digest: digest.map(Into::into), browser_download_url: "https://a/b".into() };
        Release { tag_name: tag.into(), assets: vec![asset] }
    }

    #[test]
    fn only_newer_versions_with_a_hash_are_taken() {
        let digest = format!("sha256:{}", "a".repeat(64));
        assert!(installer(release("v999.0.0", Some(&digest))).unwrap().is_some());
        for old in ["v0.0.1", concat!("v", env!("CARGO_PKG_VERSION")), "nightly", "v999"] {
            assert!(installer(release(old, Some(&digest))).unwrap().is_none(), "{old}");
        }
        assert!(installer(release("v999.0.0", None)).is_err());
        assert!(number("v0.10.0") > number("0.9.9"));
    }

    #[test]
    fn the_newest_installer_waits_and_the_rest_goes() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["v0.0.1.exe", "v998.0.0.exe", "v999.0.0.exe", "installing.exe", "part"] {
            std::fs::write(temp.path().join(name), "").unwrap();
        }
        assert_eq!(waiting(temp.path()), Some(temp.path().join("v999.0.0.exe")));
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
        assert_eq!(waiting(&temp.path().join("none")), None);
    }
}
