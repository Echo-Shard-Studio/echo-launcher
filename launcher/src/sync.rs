//! Installs, updates and checks an instance.
//!
//! An instance folder holds `game/` (what Minecraft sees) plus our own `state.json`,
//! `staging/` and `backup/`. Every download is checked in `staging/` before `game/` changes,
//! and `state.json` is written last, so an interrupted update simply runs again.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail, ensure};
use echo_shared::{LockMode, Pack, PackFile, sha256_file};
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use serde::{Deserialize, Serialize};

const PARALLEL_DOWNLOADS: usize = 8;

pub struct Instance {
    dir: PathBuf,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Ready,
    /// Files changed by the player in a folder whose owner chose *refuse*. Nothing was touched.
    Refused(Vec<String>),
}

/// What the last completed sync left behind.
#[derive(Default, Serialize, Deserialize)]
struct State {
    pack: Option<Pack>,
    /// Checksum of each file as the pack last provided it, by path.
    files: BTreeMap<String, String>,
}

#[derive(Default)]
struct Plan<'a> {
    install: Vec<&'a PackFile>,
    /// Files we installed and the pack dropped.
    remove: Vec<String>,
    /// Files the player added to a locked folder.
    backup: Vec<String>,
    /// What *refuse* folders object to.
    refused: Vec<String>,
    files: BTreeMap<String, String>,
}

impl Instance {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn game_dir(&self) -> PathBuf {
        self.dir.join("game")
    }

    /// The pack last synced, without the extras the player left out.
    pub fn installed_pack(&self) -> anyhow::Result<Option<Pack>> {
        let State { pack, files } = self.read_state()?;
        Ok(pack.map(|mut pack| {
            pack.files.retain(|file| file.option.is_none() || files.contains_key(&file.path.to_lowercase()));
            pack
        }))
    }

    /// Makes the instance match `pack`, keeping what belongs to the player.
    ///
    /// Run it before every start, never while the game runs. `options` holds the ids the player
    /// switched on. `repair` is the player's consent to restore *refuse* folders.
    /// `fetch` downloads one file to the given path; its content is checked here.
    pub async fn sync<F>(
        &self,
        pack: &Pack,
        options: &BTreeSet<String>,
        repair: bool,
        fetch: impl Fn(PackFile, PathBuf) -> F,
    ) -> anyhow::Result<Outcome>
    where
        F: Future<Output = anyhow::Result<()>>,
    {
        pack.validate()?;
        // ponytail: hashing runs on the worker thread, which has nothing else to do meanwhile.
        let state = self.read_state()?;
        let plan = self.plan(pack, options, &state)?;
        if !plan.refused.is_empty() && !repair {
            return Ok(Outcome::Refused(plan.refused));
        }

        let staging = self.dir.join("staging");
        fs::create_dir_all(&staging)?;
        // Two paths may share the same content: download it once.
        let downloads: BTreeMap<_, _> = plan.install.iter().map(|file| (&file.sha256, *file)).collect();
        stream::iter(downloads.into_values().map(|file| {
            let staged = staging.join(&file.sha256);
            let fetched = fetch(file.clone(), staged.clone());
            async move {
                // Left over from an interrupted update.
                if is_intact(&staged, file)? {
                    return Ok(());
                }
                fetched.await.with_context(|| format!("could not download {}", file.path))?;
                ensure!(is_intact(&staged, file)?, "{} was damaged or altered during download", file.path);
                Ok(())
            }
        }))
        .buffer_unordered(PARALLEL_DOWNLOADS)
        .try_collect::<()>()
        .await?;

        self.apply(&plan, &staging)?;
        self.write_state(&State { pack: Some(pack.clone()), files: plan.files })?;
        // Only now: until the state is saved these files let an interrupted update resume.
        fs::remove_dir_all(&staging)?;
        Ok(Outcome::Ready)
    }

    fn plan<'a>(&self, pack: &'a Pack, options: &BTreeSet<String>, state: &State) -> anyhow::Result<Plan<'a>> {
        let game = self.game_dir();
        let mut plan = Plan::default();
        let wanted: BTreeMap<String, &PackFile> = pack
            .files
            .iter()
            .filter(|file| file.option.as_ref().is_none_or(|id| options.contains(id)))
            .map(|file| (file.path.to_lowercase(), file))
            .collect();
        // Keys are lowercase, so a file whose case changed still finds its history.
        let known = |path: &str| state.files.get(&path.to_lowercase());
        let refuses = |path: &str| pack.locks_on(path).any(|lock| lock.mode == LockMode::Refuse);

        for (key, file) in &wanted {
            let base = known(&file.path);
            let current = checksum(&game, &file.path)?;
            let up_to_date = current.as_ref() == Some(&file.sha256);

            if pack.belongs_to_player(&file.path) {
                // Only ever provided once, even if the player deleted it since.
                if base.is_none() && current.is_none() {
                    plan.install.push(file);
                }
                plan.files.insert(key.clone(), file.sha256.clone());
            } else if pack.locks_on(&file.path).next().is_some() {
                // On a first install `base` and `current` are both `None`: nothing was changed.
                if !up_to_date && current.as_ref() != base && refuses(&file.path) {
                    plan.refused.push(file.path.clone());
                }
                if !up_to_date {
                    plan.install.push(file);
                }
                plan.files.insert(key.clone(), file.sha256.clone());
            } else if up_to_date {
                plan.files.insert(key.clone(), file.sha256.clone());
            } else if current.as_ref() == base {
                plan.install.push(file);
                plan.files.insert(key.clone(), file.sha256.clone());
            } else if let Some(base) = base {
                // Changed or deleted by the player: theirs stays, and we remember what it was.
                plan.files.insert(key.clone(), base.clone());
            }
        }

        let was_players = |path: &str| {
            pack.belongs_to_player(path) || state.pack.as_ref().is_some_and(|old| old.belongs_to_player(path))
        };
        // Files we installed that the pack dropped, unless the player changed them.
        for (key, base) in state.files.iter().filter(|(key, _)| !wanted.contains_key(*key)) {
            let path = state
                .pack
                .iter()
                .flat_map(|old| &old.files)
                .find(|file| file.path.to_lowercase() == *key)
                .map_or(key.as_str(), |file| file.path.as_str());
            // state.json is editable: never let it point outside the game folder.
            if echo_shared::is_safe_path(path) && !was_players(path) && checksum(&game, path)?.as_ref() == Some(base) {
                plan.remove.push(path.to_owned());
            }
        }

        let mut present = BTreeSet::new();
        for lock in &pack.locks {
            list_files(&game, &lock.folder, &mut present)?;
        }
        for path in present {
            let expected = wanted.contains_key(&path.to_lowercase()) || plan.remove.contains(&path);
            if !expected && !pack.belongs_to_player(&path) {
                if refuses(&path) {
                    plan.refused.push(path.clone());
                }
                plan.backup.push(path);
            }
        }
        Ok(plan)
    }

    fn apply(&self, plan: &Plan, staging: &Path) -> anyhow::Result<()> {
        let game = self.game_dir();
        fs::create_dir_all(&game)?;
        for path in &plan.backup {
            self.back_up(&game.join(path), path).with_context(|| format!("could not move {path} aside"))?;
        }
        for path in &plan.remove {
            match fs::remove_file(game.join(path)) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(error).with_context(|| format!("could not remove {path}"));
                }
                _ => {}
            }
        }
        for file in &plan.install {
            let target = game.join(&file.path);
            let parent = target.parent().unwrap_or(&game);
            fs::create_dir_all(parent)?;
            if passes_through_link(&game, &file.path)? {
                bail!("{} is in a folder that is a link; replace it with a normal folder", file.path);
            }
            // Copied inside staging then renamed: a crash never leaves half a file in the game,
            // and the staged original survives for a second path or a resumed update.
            let partial = staging.join("next.part");
            fs::copy(staging.join(&file.sha256), &partial)
                .and_then(|_| fs::rename(&partial, &target))
                .with_context(|| format!("could not write {}", file.path))?;
        }
        Ok(())
    }

    /// Moves a file to `backup/`, without ever replacing a different one already there.
    fn back_up(&self, source: &Path, path: &str) -> io::Result<()> {
        let base = self.dir.join("backup").join(path);
        if let Some(parent) = base.parent() {
            fs::create_dir_all(parent)?;
        }
        let same = |target: &Path| -> io::Result<bool> {
            let plain = source.symlink_metadata()?.is_file() && target.symlink_metadata()?.is_file();
            Ok(plain && sha256_file(source)? == sha256_file(target)?)
        };
        let mut target = base.clone();
        let mut copy = 1;
        while target.symlink_metadata().is_ok() {
            if same(&target)? {
                return fs::remove_file(source);
            }
            copy += 1;
            let mut name = base.as_os_str().to_owned();
            name.push(format!(".{copy}"));
            target = name.into();
        }
        fs::rename(source, target)
    }

    fn read_state(&self) -> anyhow::Result<State> {
        match fs::read(self.dir.join("state.json")) {
            // Without its history the sync is only more careful: it keeps every file it cannot explain.
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(State::default()),
            Err(error) => Err(error).context("could not read the instance state"),
        }
    }

    fn write_state(&self, state: &State) -> anyhow::Result<()> {
        let partial = self.dir.join("state.json.part");
        fs::write(&partial, serde_json::to_vec(state)?)?;
        fs::rename(partial, self.dir.join("state.json")).context("could not save the instance state")
    }
}

fn is_intact(path: &Path, file: &PackFile) -> io::Result<bool> {
    match path.metadata() {
        Ok(found) => Ok(found.len() == file.size && sha256_file(path)? == file.sha256),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The checksum of a game file, or `None` if it does not exist. Links and folders
/// get a value no checksum can equal: they are never what the pack provided.
fn checksum(game: &Path, path: &str) -> io::Result<Option<String>> {
    if passes_through_link(game, path)? {
        return Ok(Some("link".into()));
    }
    let target = game.join(path);
    match target.symlink_metadata() {
        Ok(found) if found.is_file() => sha256_file(&target).map(Some),
        Ok(_) => Ok(Some("not a file".into())),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether one of the folders leading to `path` is a link, which could lead outside the instance.
fn passes_through_link(game: &Path, path: &str) -> io::Result<bool> {
    let mut folder = game.to_path_buf();
    let mut names: Vec<_> = path.split('/').collect();
    names.pop();
    for name in names {
        folder.push(name);
        match folder.symlink_metadata() {
            Ok(found) if found.is_symlink() => return Ok(true),
            Ok(_) => {}
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// Adds every file under `path` to `found`. Links are listed, never followed.
fn list_files(game: &Path, path: &str, found: &mut BTreeSet<String>) -> anyhow::Result<()> {
    let full = game.join(path);
    match full.symlink_metadata() {
        Ok(entry) if entry.is_dir() => {
            for entry in fs::read_dir(&full)? {
                let name = entry?.file_name();
                let Some(name) = name.to_str() else {
                    bail!("{} contains a file whose name cannot be read", full.display());
                };
                list_files(game, &format!("{path}/{name}"), found)?;
            }
        }
        Ok(_) => {
            found.insert(path.to_owned());
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use echo_shared::{FORMAT, Loader, Lock, PackOption};
    use std::cell::RefCell;

    struct Fixture {
        _temp: tempfile::TempDir,
        instance: Instance,
        content: BTreeMap<String, String>,
        /// Paths downloaded so far.
        fetched: RefCell<Vec<String>>,
        /// Paths whose download fails or arrives altered.
        broken: BTreeMap<String, Option<String>>,
        pack: Pack,
    }

    fn sha(text: &str) -> String {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), text).unwrap();
        sha256_file(file.path()).unwrap()
    }

    fn lock(folder: &str, mode: LockMode) -> Lock {
        Lock { folder: folder.into(), mode }
    }

    impl Fixture {
        fn new(files: &[(&str, &str)], locks: Vec<Lock>) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let pack = Pack {
                format: FORMAT,
                version: 1,
                minecraft: "1.21.1".into(),
                loader: Loader::Vanilla,
                loader_version: String::new(),
                files: vec![],
                locks,
                player_owned: vec![],
                options: vec![],
            };
            let mut fixture = Self {
                instance: Instance::new(temp.path().join("event")),
                _temp: temp,
                content: BTreeMap::new(),
                fetched: RefCell::default(),
                broken: BTreeMap::new(),
                pack,
            };
            fixture.publish(files);
            fixture
        }

        fn publish(&mut self, files: &[(&str, &str)]) {
            self.pack.version += 1;
            self.pack.files = files
                .iter()
                .map(|(path, text)| PackFile {
                    path: path.to_string(),
                    size: text.len() as u64,
                    sha256: sha(text),
                    url: String::new(),
                    option: None,
                })
                .collect();
            self.content = files.iter().map(|(path, text)| (path.to_string(), text.to_string())).collect();
        }

        fn try_sync(&self, options: &[&str], repair: bool) -> anyhow::Result<Outcome> {
            let options = options.iter().map(|id| id.to_string()).collect();
            let run = self.instance.sync(&self.pack, &options, repair, |file, target| async move {
                self.fetched.borrow_mut().push(file.path.clone());
                match self.broken.get(&file.path) {
                    Some(None) => bail!("connection lost"),
                    Some(Some(text)) => fs::write(target, text)?,
                    None => fs::write(target, &self.content[&file.path])?,
                }
                Ok(())
            });
            tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(run)
        }

        fn sync(&self) -> Outcome {
            self.try_sync(&[], false).unwrap()
        }

        fn write(&self, path: &str, text: &str) {
            let target = self.instance.game_dir().join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, text).unwrap();
        }

        fn delete(&self, path: &str) {
            fs::remove_file(self.instance.game_dir().join(path)).unwrap();
        }

        fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.instance.game_dir().join(path)).ok()
        }

        fn backup(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.instance.dir.join("backup").join(path)).ok()
        }
    }

    #[test]
    fn an_update_keeps_worlds_settings_and_keybinds() {
        let mut f = Fixture::new(&[("mods/a.jar", "a1"), ("options.txt", "key:w"), ("servers.dat", "s1")], vec![lock("mods", LockMode::Repair)]);
        f.sync();
        assert_eq!(f.read("options.txt").unwrap(), "key:w");

        f.write("options.txt", "key:z");
        f.write("saves/world/level.dat", "my world");
        f.write("screenshots/1.png", "png");
        f.delete("servers.dat");
        // The new pack changes the defaults, ships a world with the same name, and drops a mod.
        f.publish(&[("mods/b.jar", "b1"), ("options.txt", "key:q"), ("servers.dat", "s2"), ("saves/world/level.dat", "pack world")]);
        assert_eq!(f.sync(), Outcome::Ready);

        assert_eq!(f.read("options.txt").unwrap(), "key:z");
        assert_eq!(f.read("saves/world/level.dat").unwrap(), "my world");
        assert_eq!(f.read("screenshots/1.png").unwrap(), "png");
        assert_eq!(f.read("servers.dat"), None);
        assert_eq!((f.read("mods/a.jar"), f.read("mods/b.jar").unwrap()), (None, "b1".into()));

        // Even a pack that drops these files, or tries to lock them, leaves them alone.
        f.publish(&[]);
        f.pack.locks = vec![lock("saves", LockMode::Repair), lock("options.txt", LockMode::Repair)];
        f.sync();
        assert_eq!(f.read("options.txt").unwrap(), "key:z");
        assert_eq!(f.read("saves/world/level.dat").unwrap(), "my world");
    }

    #[test]
    fn repair_restores_the_pack_and_keeps_extra_files_aside() {
        let f = Fixture::new(&[("mods/a.jar", "a1"), ("mods/b.jar", "b1")], vec![lock("mods", LockMode::Repair)]);
        f.sync();
        for text in ["cheat", "cheat", "other cheat"] {
            f.write("mods/a.jar", "edited");
            let _ = fs::remove_file(f.instance.game_dir().join("mods/b.jar"));
            f.write("mods/sub/x.jar", text);
            assert_eq!(f.sync(), Outcome::Ready);
            assert_eq!(f.read("mods/a.jar").unwrap(), "a1");
            assert_eq!(f.read("mods/b.jar").unwrap(), "b1");
            assert_eq!(f.read("mods/sub/x.jar"), None);
        }
        // The same file is kept once, a different one beside it.
        assert_eq!(f.backup("mods/sub/x.jar").unwrap(), "cheat");
        assert_eq!(f.backup("mods/sub/x.jar.2").unwrap(), "other cheat");
        assert_eq!(f.backup("mods/sub/x.jar.3"), None);
    }

    #[test]
    fn refuse_lists_the_changes_and_touches_nothing_until_the_player_agrees() {
        let mut f = Fixture::new(&[("mods/a.jar", "a1"), ("mods/b.jar", "b1")], vec![lock("mods", LockMode::Refuse)]);
        assert_eq!(f.sync(), Outcome::Ready);
        // A normal update is not a change made by the player.
        f.publish(&[("mods/a.jar", "a2"), ("mods/b.jar", "b1"), ("mods/c.jar", "c1")]);
        assert_eq!(f.sync(), Outcome::Ready);

        f.write("mods/a.jar", "edited");
        f.delete("mods/b.jar");
        f.write("mods/x.jar", "cheat");
        assert_eq!(f.sync(), Outcome::Refused(vec!["mods/a.jar".into(), "mods/b.jar".into(), "mods/x.jar".into()]));
        assert_eq!(f.read("mods/a.jar").unwrap(), "edited");
        assert_eq!(f.read("mods/x.jar").unwrap(), "cheat");

        assert_eq!(f.try_sync(&[], true).unwrap(), Outcome::Ready);
        assert_eq!(f.read("mods/a.jar").unwrap(), "a2");
        assert_eq!(f.read("mods/x.jar"), None);
        assert_eq!(f.sync(), Outcome::Ready);
    }

    #[test]
    fn an_unlocked_file_updates_until_the_player_changes_it() {
        let mut f = Fixture::new(&[("config/a", "1"), ("config/b", "1"), ("config/c", "1"), ("config/d", "1")], vec![]);
        f.sync();
        f.write("config/b", "mine");
        f.delete("config/c");
        f.write("config/d", "mine");
        for version in ["2", "3"] {
            f.publish(&[("config/a", version), ("config/b", version), ("config/c", version)]);
            f.sync();
            assert_eq!(f.read("config/a").unwrap(), version);
            assert_eq!(f.read("config/b").unwrap(), "mine");
            assert_eq!(f.read("config/c"), None);
            assert_eq!(f.read("config/d").unwrap(), "mine");
        }
    }

    #[test]
    fn a_locked_folder_spares_only_player_files() {
        let mut f = Fixture::new(&[("config/voice.toml", "mic=default"), ("config/rules.toml", "r1")], vec![lock("config", LockMode::Refuse)]);
        f.pack.player_owned = vec!["config/voice.toml".into(), "config/minimap".into()];
        f.sync();
        f.write("config/voice.toml", "mic=mine");
        f.write("config/minimap/points", "home");
        assert_eq!(f.sync(), Outcome::Ready);
        assert_eq!(f.read("config/voice.toml").unwrap(), "mic=mine");
        assert_eq!(f.read("config/minimap/points").unwrap(), "home");

        f.write("config/generated.toml", "by a mod");
        assert_eq!(f.sync(), Outcome::Refused(vec!["config/generated.toml".into()]));
        f.delete("config/generated.toml");
        f.write("config/rules.toml", "edited");
        assert_eq!(f.sync(), Outcome::Refused(vec!["config/rules.toml".into()]));
    }

    #[test]
    fn a_failed_or_altered_download_changes_nothing_and_the_retry_resumes() {
        let mut f = Fixture::new(&[("mods/a.jar", "a1"), ("mods/b.jar", "b1")], vec![lock("mods", LockMode::Refuse)]);
        f.sync();
        f.publish(&[("mods/a.jar", "a2"), ("mods/b.jar", "b2")]);
        // Same length, so only the checksum can tell.
        for broken in [None, Some("bX".to_string())] {
            f.broken = BTreeMap::from([("mods/b.jar".into(), broken)]);
            assert!(f.try_sync(&[], false).is_err());
            assert_eq!(f.read("mods/a.jar").unwrap(), "a1");
            assert_eq!(f.read("mods/b.jar").unwrap(), "b1");
        }
        f.broken.clear();
        fs::write(f.instance.dir.join("staging").join(sha("a2")), "a2").unwrap();
        // Interrupted halfway through replacing the files, before the state was saved.
        f.write("mods/a.jar", "a2");
        f.fetched.borrow_mut().clear();
        assert_eq!(f.sync(), Outcome::Ready);
        assert_eq!(f.read("mods/b.jar").unwrap(), "b2");
        assert_eq!(*f.fetched.borrow(), ["mods/b.jar"]);
        assert!(!f.instance.dir.join("staging").exists());
    }

    #[test]
    fn options_can_be_switched_on_and_off() {
        let mut f = Fixture::new(&[("mods/a.jar", "a1"), ("mods/map.jar", "m1")], vec![lock("mods", LockMode::Refuse)]);
        f.pack.options = vec![PackOption { id: "map".into(), name: "Minimap".into(), default: false }];
        f.pack.files[1].option = Some("map".into());
        for _ in 0..2 {
            assert_eq!(f.try_sync(&["map"], false).unwrap(), Outcome::Ready);
            assert_eq!(f.read("mods/map.jar").unwrap(), "m1");
            assert_eq!(f.sync(), Outcome::Ready);
            assert_eq!(f.read("mods/map.jar"), None);
        }
        assert_eq!(f.backup("mods/map.jar"), None);
    }

    #[test]
    fn a_hostile_pack_or_state_cannot_leave_the_game_folder() {
        let mut f = Fixture::new(&[("mods/a.jar", "a1")], vec![]);
        f.sync();
        let outside = f.instance.dir.join("outside.txt");
        fs::write(&outside, "keep").unwrap();

        let state = format!(r#"{{"pack":null,"files":{{"../outside.txt":"{}"}}}}"#, sha("keep"));
        fs::write(f.instance.dir.join("state.json"), state).unwrap();
        f.sync();
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");

        f.publish(&[("../outside.txt", "evil")]);
        assert!(f.try_sync(&[], false).is_err());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
    }

    #[cfg(unix)]
    #[test]
    fn a_locked_folder_replaced_by_a_link_is_restored_without_following_it() {
        let f = Fixture::new(&[("mods/a.jar", "a1")], vec![lock("mods", LockMode::Repair)]);
        f.sync();
        let elsewhere = f.instance.dir.join("elsewhere");
        fs::rename(f.instance.game_dir().join("mods"), &elsewhere).unwrap();
        fs::write(elsewhere.join("cheat.jar"), "cheat").unwrap();
        std::os::unix::fs::symlink(&elsewhere, f.instance.game_dir().join("mods")).unwrap();

        assert_eq!(f.sync(), Outcome::Ready);
        assert!(!f.instance.game_dir().join("mods").is_symlink());
        assert_eq!(f.read("mods/a.jar").unwrap(), "a1");
        assert_eq!(f.read("mods/cheat.jar"), None);
        assert!(elsewhere.join("cheat.jar").exists());
    }
}
