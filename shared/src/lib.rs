//! The Echo pack format, shared by the launcher and the server.

pub mod api;

use std::collections::BTreeSet;
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const FORMAT: u32 = 1;

/// What belongs to the player in every pack: installed once, then never touched.
const PLAYER_DATA: [&str; 4] = ["saves", "screenshots", "options.txt", "servers.dat"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pack {
    pub format: u32,
    pub version: u64,
    pub minecraft: String,
    pub loader: Loader,
    /// Empty for vanilla.
    #[serde(default)]
    pub loader_version: String,
    pub files: Vec<PackFile>,
    #[serde(default)]
    pub locks: Vec<Lock>,
    /// Files or folders the player may change even inside a locked folder.
    #[serde(default)]
    pub player_owned: Vec<String>,
    /// Extras the player can switch on or off.
    #[serde(default)]
    pub options: Vec<PackOption>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Loader {
    Vanilla,
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackFile {
    /// Relative to the game folder, always with `/`.
    pub path: String,
    pub size: u64,
    /// Lowercase hexadecimal.
    pub sha256: String,
    pub url: String,
    /// The [`PackOption`] this file belongs to; `None` means always installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lock {
    pub folder: String,
    pub mode: LockMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LockMode {
    Repair,
    Refuse,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PackOption {
    pub id: String,
    pub name: String,
    pub default: bool,
}

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum PackError {
    #[error("this event needs a newer launcher (pack format {0})")]
    Format(u32),
    #[error("the pack gives an invalid game or loader version")]
    Version,
    #[error("the pack contains a forbidden path: {0:?}")]
    Path(String),
    #[error("the pack lists {0:?} twice")]
    Duplicate(String),
    #[error("the pack gives an invalid checksum for {0:?}")]
    Checksum(String),
    #[error("{0:?} belongs to an option the pack does not define")]
    Option(String),
}

impl Pack {
    /// Must pass before anything in the pack is trusted.
    pub fn validate(&self) -> Result<(), PackError> {
        if self.format != FORMAT {
            return Err(PackError::Format(self.format));
        }
        // These end up in folder names and addresses.
        let modded = self.loader != Loader::Vanilla;
        if !is_version(&self.minecraft) || (modded && !is_version(&self.loader_version)) {
            return Err(PackError::Version);
        }
        let folders = self.locks.iter().map(|lock| &lock.folder);
        for path in self.files.iter().map(|file| &file.path).chain(folders).chain(&self.player_owned) {
            if !is_safe_path(path) {
                return Err(PackError::Path(path.clone()));
            }
        }
        let mut seen = BTreeSet::new();
        for file in &self.files {
            // Windows ignores case, so two such files would overwrite each other there.
            if !seen.insert(file.path.to_lowercase()) {
                return Err(PackError::Duplicate(file.path.clone()));
            }
            if !is_hash(&file.sha256, 64) {
                return Err(PackError::Checksum(file.path.clone()));
            }
            if let Some(option) = &file.option
                && !self.options.iter().any(|known| known.id == *option)
            {
                return Err(PackError::Option(file.path.clone()));
            }
        }
        Ok(())
    }

    pub fn belongs_to_player(&self, path: &str) -> bool {
        PLAYER_DATA.iter().any(|folder| is_under(path, folder))
            || self.player_owned.iter().any(|folder| is_under(path, folder))
    }

    /// The locks covering `path`. The player's own files are never locked.
    pub fn locks_on<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a Lock> {
        let free = self.belongs_to_player(path);
        self.locks.iter().filter(move |lock| !free && is_under(path, &lock.folder))
    }
}

fn is_version(version: &str) -> bool {
    (1..=64).contains(&version.len())
        && version.starts_with(|c: char| c.is_ascii_alphanumeric())
        && version.bytes().all(|byte| byte.is_ascii_alphanumeric() || b".+-_".contains(&byte))
}

/// Whether `text` is a lowercase hexadecimal hash of `length` characters.
pub fn is_hash(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `path` is `folder` or inside it, ignoring case like Windows does.
pub fn is_under(path: &str, folder: &str) -> bool {
    let (path, folder) = (path.to_lowercase(), folder.to_lowercase());
    path.strip_prefix(&folder).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Accepts only plain relative paths that mean the same thing on Windows and Linux.
pub fn is_safe_path(path: &str) -> bool {
    path.len() <= 200 && path.split('/').all(is_safe_name)
}

fn is_safe_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ["COM", "LPT"].iter().any(|port| {
            stem.strip_prefix(port).is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| "0123456789¹²³".contains(c)))
        });
    // Refusing a trailing dot also refuses "." and "..".
    !name.is_empty()
        && !device
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c.is_control() || r#"\:*?"<>|"#.contains(c))
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        match file.read(&mut buffer)? {
            0 => return Ok(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()),
            read => hasher.update(&buffer[..read]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_relative_paths_are_safe() {
        for path in ["mods/sodium-0.8.15+mc1.21.1.jar", "config/a b/c.json", "options.txt", "mods/com10.jar", "config/.hidden"] {
            assert!(is_safe_path(path), "{path}");
        }
        for path in [
            "", "/etc/passwd", "../x", "mods/../../x", "mods/./x", "mods//x", "mods/", "C:/x", "C:x", "mods\\..\\x",
            "mods/x.", "mods/x ", "mods/x:stream", "NUL", "config/con.txt", "config/COM1.json", "mods/a\0b", "~/../x",
        ] {
            assert!(!is_safe_path(path), "{path:?}");
        }
    }

    #[test]
    fn folders_match_whole_names_in_any_case() {
        assert!(is_under("Mods/a.jar", "mods"));
        assert!(is_under("mods", "mods"));
        assert!(!is_under("modsextra/a.jar", "mods"));
    }
}
