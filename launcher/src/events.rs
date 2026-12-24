//! The events joined on this computer, and the server they come from.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use echo_shared::api::{Event, normalize_code};
use echo_shared::{Pack, PackFile, is_hash, sha256_file};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt as _;

use crate::sync::Instance;

const SERVER: &str = "https://echolauncher.fluff.games";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Joined {
    /// As the server last described it, to play without a connection.
    pub event: Event,
    /// Closed by its owner.
    #[serde(default)]
    pub closed: bool,
    /// The extras the player switched on or off, by id. The pack decides for the others.
    #[serde(default)]
    pub choices: BTreeMap<String, bool>,
}

/// What the player can do with an event. Sizes are what is left to download.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status {
    /// Nothing published yet.
    Soon,
    Closed,
    Install(u64),
    Update(u64),
    Ready,
}

impl Joined {
    /// The extras to install.
    pub fn options(&self) -> BTreeSet<String> {
        let options = self.event.pack.iter().flat_map(|pack| &pack.options);
        options.filter(|option| *self.choices.get(&option.id).unwrap_or(&option.default)).map(|option| option.id.clone()).collect()
    }

    pub fn status(&self, installed: Option<&Pack>) -> Status {
        match (&self.event.pack, installed) {
            _ if self.closed => Status::Closed,
            (None, _) => Status::Soon,
            (Some(pack), None) => Status::Install(download_size(pack, &self.options(), None)),
            (Some(pack), Some(installed)) => match download_size(pack, &self.options(), Some(installed)) {
                0 => Status::Ready,
                size => Status::Update(size),
            },
        }
    }
}

pub fn download_size(pack: &Pack, options: &BTreeSet<String>, installed: Option<&Pack>) -> u64 {
    let have: BTreeSet<&str> = installed.iter().flat_map(|pack| &pack.files).map(|file| file.sha256.as_str()).collect();
    let wanted = pack.files.iter().filter(|file| file.option.as_ref().is_none_or(|id| options.contains(id)));
    // Two paths may share the same content: it is downloaded once.
    let missing: BTreeMap<&str, u64> =
        wanted.filter(|file| !have.contains(file.sha256.as_str())).map(|file| (file.sha256.as_str(), file.size)).collect();
    missing.values().sum()
}

/// The joined events, kept in `events.json`, and a folder for each.
pub struct Library {
    dir: PathBuf,
    pub joined: Vec<Joined>,
}

impl Library {
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let joined = match std::fs::read(dir.join("events.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                eprintln!("events.json is damaged, the codes must be entered again: {error}");
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        // The file is editable, and codes become folder names.
        let is_code = |joined: &Joined| normalize_code(&joined.event.code).as_ref() == Some(&joined.event.code);
        Self { dir, joined: joined.into_iter().filter(is_code).collect() }
    }

    pub fn instance(&self, code: &str) -> Instance {
        Instance::new(self.dir.join("events").join(code))
    }

    pub fn find(&self, code: &str) -> Option<&Joined> {
        self.joined.iter().find(|joined| joined.event.code == code)
    }

    /// Where the picture of an event is kept.
    pub fn banner(&self, event: &Event) -> Option<PathBuf> {
        let sha256 = event.info.banner.as_ref().filter(|sha256| is_hash(sha256, 64))?;
        Some(self.dir.join("banners").join(sha256))
    }

    pub fn choose(&mut self, code: &str, option: String, on: bool) {
        if let Some(known) = self.joined.iter_mut().find(|known| known.event.code == code) {
            known.choices.insert(option, on);
        }
    }

    /// Takes the event off the list and deletes its folder, worlds included.
    pub fn remove(&mut self, code: &str) -> anyhow::Result<()> {
        // Only a joined event, whose code was checked, names a folder to delete.
        if self.find(code).is_none() {
            return Ok(());
        }
        match std::fs::remove_dir_all(self.dir.join("events").join(code)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        self.joined.retain(|known| known.event.code != code);
        self.save()
    }

    /// Adds the event first in the list, or replaces what was known of it.
    pub fn remember(&mut self, event: Event) {
        match self.joined.iter_mut().find(|known| known.event.code == event.code) {
            Some(known) => (known.event, known.closed) = (event, false),
            None => self.joined.insert(0, Joined { event, closed: false, choices: BTreeMap::new() }),
        }
    }

    pub fn close(&mut self, code: &str) {
        self.joined.iter_mut().filter(|known| known.event.code == code).for_each(|known| known.closed = true);
    }

    pub fn save(&self) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let partial = self.dir.join("events.json.part");
        std::fs::write(&partial, serde_json::to_vec(&self.joined)?)?;
        Ok(std::fs::rename(partial, self.dir.join("events.json"))?)
    }
}

pub const MAX_BANNER: u64 = 8 << 20;

/// PNG, JPEG or WebP, whatever the name says.
pub fn is_picture(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xff\xd8\xff")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
}

/// Why the server gave no event.
#[derive(Debug, PartialEq)]
pub enum NoEvent {
    Unknown,
    Closed,
    TooManyAttempts,
    ServerDown,
    NoConnection,
}

#[derive(Clone)]
pub struct Server {
    pub(crate) http: Client,
    pub(crate) url: String,
}

impl Server {
    pub fn new() -> anyhow::Result<Self> {
        let other = std::env::var("ECHO_SERVER").ok().filter(|_| cfg!(debug_assertions));
        Self::at(other.unwrap_or_else(|| SERVER.into()))
    }

    pub(crate) fn at(url: String) -> anyhow::Result<Self> {
        let http = Client::builder().connect_timeout(Duration::from_secs(10)).read_timeout(Duration::from_secs(30)).build()?;
        Ok(Self { http, url })
    }

    pub async fn look_up(&self, code: &str) -> Result<Event, NoEvent> {
        let request = self.http.get(format!("{}/api/events/{code}", self.url)).timeout(Duration::from_secs(20));
        let reply = request.send().await.map_err(|error| {
            eprintln!("looking up {code}: {error:#}");
            NoEvent::NoConnection
        })?;
        match reply.status() {
            StatusCode::OK => {}
            StatusCode::NOT_FOUND => return Err(NoEvent::Unknown),
            StatusCode::GONE => return Err(NoEvent::Closed),
            StatusCode::TOO_MANY_REQUESTS => return Err(NoEvent::TooManyAttempts),
            status => {
                eprintln!("looking up {code}: the server answered {status}");
                return Err(NoEvent::ServerDown);
            }
        }
        let event: Event = reply.json().await.map_err(|error| {
            eprintln!("looking up {code}: {error:#}");
            NoEvent::ServerDown
        })?;
        // It names a folder.
        if event.code == code { Ok(event) } else { Err(NoEvent::ServerDown) }
    }

    /// Informative only, so failures do not matter.
    pub async fn count_install(&self, code: &str) {
        let request = self.http.post(format!("{}/api/events/{code}/installed", self.url)).timeout(Duration::from_secs(5));
        drop(request.send().await);
    }

    /// Downloads the picture of an event, unless it is already there.
    pub async fn banner(&self, sha256: &str, target: &Path) -> anyhow::Result<()> {
        if target.exists() {
            return Ok(());
        }
        std::fs::create_dir_all(target.parent().context("no folder")?)?;
        let partial = target.with_extension("part");
        let file = PackFile {
            path: "banner".into(),
            size: MAX_BANNER,
            sha256: sha256.into(),
            url: format!("{}/files/{sha256}", self.url),
            option: None,
        };
        self.download(&file, &partial, |_| ()).await?;
        ensure!(sha256_file(&partial)? == sha256, "the banner arrived damaged");
        ensure!(is_picture(&std::fs::read(&partial)?), "the banner is not a picture");
        Ok(std::fs::rename(partial, target)?)
    }

    /// Downloads one file of a pack. `sync` checks its content.
    pub async fn download(&self, file: &PackFile, target: &Path, received: impl Fn(u64)) -> anyhow::Result<()> {
        let mut reply = self.http.get(&file.url).send().await?.error_for_status()?;
        let mut output = tokio::fs::File::create(target).await?;
        let mut total = 0;
        while let Some(chunk) = reply.chunk().await? {
            total += chunk.len() as u64;
            // Never fill the disk with more than the pack announced.
            ensure!(total <= file.size, "{} is larger than announced", file.path);
            output.write_all(&chunk).await?;
            received(chunk.len() as u64);
        }
        Ok(output.flush().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use echo_shared::api::EventInfo;
    use echo_shared::{FORMAT, Loader, PackOption};

    fn pack(files: &[(&str, u64, Option<&str>)]) -> Pack {
        Pack {
            format: FORMAT,
            version: 1,
            minecraft: "1.21.1".into(),
            loader: Loader::Vanilla,
            loader_version: String::new(),
            files: files
                .iter()
                .enumerate()
                .map(|(index, (sha256, size, option))| PackFile {
                    path: format!("mods/{index}.jar"),
                    size: *size,
                    sha256: sha256.to_string(),
                    url: String::new(),
                    option: option.map(Into::into),
                })
                .collect(),
            locks: vec![],
            player_owned: vec![],
            options: ["on", "off"].map(|id| PackOption { id: id.into(), name: id.into(), default: id == "on" }).into(),
        }
    }

    fn event(code: &str, pack: Option<Pack>) -> Event {
        Event { code: code.into(), info: EventInfo { name: "Party".into(), ..Default::default() }, organiser: "Owner".into(), pack }
    }

    #[test]
    fn the_status_tells_what_is_left_to_download() {
        let new = pack(&[("a", 10, None), ("a", 10, None), ("b", 5, None), ("c", 100, Some("off")), ("d", 1, Some("on"))]);
        let old = pack(&[("a", 10, None)]);
        let mut joined = Joined { event: event("AAAA-AAAA", Some(new.clone())), closed: false, choices: BTreeMap::new() };
        assert_eq!(joined.status(None), Status::Install(16));
        assert_eq!(joined.status(Some(&old)), Status::Update(6));
        assert_eq!(joined.status(Some(&new)), Status::Ready);
        joined.choices = [("on".to_owned(), false), ("off".to_owned(), true)].into();
        assert_eq!(joined.status(None), Status::Install(115));
        joined.closed = true;
        assert_eq!(joined.status(Some(&new)), Status::Closed);
        assert_eq!(Joined { event: event("AAAA-AAAA", None), closed: false, choices: BTreeMap::new() }.status(None), Status::Soon);
    }

    #[test]
    fn joined_events_survive_a_restart_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let mut library = Library::open(dir.path());
        for code in ["AAAA-AAAA", "BBBB-BBBB", "AAAA-AAAA", "../../evil"] {
            library.remember(event(code, None));
        }
        library.close("BBBB-BBBB");
        library.choose("AAAA-AAAA", "x".into(), true);
        library.remember(event("AAAA-AAAA", None));
        assert_eq!(library.find("AAAA-AAAA").unwrap().choices.get("x"), Some(&true));
        library.save().unwrap();
        let world = dir.path().join("events/BBBB-BBBB/game/saves");
        std::fs::create_dir_all(&world).unwrap();
        library.remove("../../evil/..").unwrap();
        assert!(world.exists());
        let codes: Vec<_> = Library::open(dir.path()).joined.into_iter().map(|joined| (joined.event.code, joined.closed)).collect();
        assert_eq!(codes, [("BBBB-BBBB".to_owned(), true), ("AAAA-AAAA".to_owned(), false)]);
        library.remove("BBBB-BBBB").unwrap();
        assert!(!world.exists() && Library::open(dir.path()).find("BBBB-BBBB").is_none());
    }
}
