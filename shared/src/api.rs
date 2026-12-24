//! What the launcher and the server say to each other.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::Pack;

/// No 0/O or 1/I, so codes survive being read aloud.
pub const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const CODE_LENGTH: usize = 8;

/// Turns random bytes into an event code such as `K7QF-M2XR`.
pub fn code_from(random: [u8; CODE_LENGTH]) -> String {
    let mut code: String = random.iter().map(|byte| CODE_ALPHABET[(byte % 32) as usize] as char).collect();
    code.insert(CODE_LENGTH / 2, '-');
    code
}

/// Accepts a code however it was typed, or `None` if it cannot be one.
pub fn normalize_code(typed: &str) -> Option<String> {
    let mut code: String = typed.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    code.make_ascii_uppercase();
    let valid = code.len() == CODE_LENGTH && code.bytes().all(|byte| CODE_ALPHABET.contains(&byte));
    valid.then(|| {
        code.insert(CODE_LENGTH / 2, '-');
        code
    })
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EventInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// Address of the Minecraft server, shown to players.
    #[serde(default)]
    pub address: String,
    /// Unix seconds; informative only.
    #[serde(default)]
    pub starts_at: Option<i64>,
    /// Recommended memory for the game.
    #[serde(default)]
    pub memory_mb: Option<u32>,
    /// SHA-256 of an uploaded image.
    #[serde(default)]
    pub banner: Option<String>,
}

/// What anyone with the code can see.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub code: String,
    pub info: EventInfo,
    /// Minecraft name of the owner.
    pub organiser: String,
    /// `None` until the first publish.
    pub pack: Option<Pack>,
}

/// An event as its organisers see it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManagedEvent {
    pub code: String,
    pub info: EventInfo,
    pub is_owner: bool,
    pub disabled: bool,
    pub installs: u64,
    pub versions: Vec<u64>,
    /// Minecraft names of the accounts allowed to publish besides the owner.
    pub organisers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Publish {
    /// The server fills in `version` and every `url`.
    pub pack: Pack,
    /// How mod platforms know each file, by SHA-256.
    pub fingerprints: BTreeMap<String, Fingerprint>,
    /// SHA-256 of files the owner confirms they may redistribute.
    #[serde(default)]
    pub may_redistribute: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "lowercase")]
pub enum Published {
    Done { version: u64 },
    /// Nothing was published. Upload `upload`, settle `blocked`, then publish again.
    Incomplete {
        /// Paths our server must host and does not have yet.
        upload: Vec<String>,
        /// Paths whose CurseForge author blocks third-party downloads.
        blocked: Vec<String>,
    },
}

/// Asks where to send a file that `Published::Incomplete` listed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadRequest {
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "lowercase")]
pub enum Upload {
    /// The event has the file.
    Ready,
    /// `PUT` the file to `url` with exactly these headers, then ask again.
    Send { url: String, headers: BTreeMap<String, String> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub sha1: String,
    pub curseforge: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Challenge {
    /// Give it to Mojang's session server as `serverId`, then log in with it.
    pub server_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Login {
    pub server_id: String,
    pub username: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Problem {
    pub error: String,
}

impl Fingerprint {
    pub fn of_file(path: &Path) -> io::Result<Self> {
        let content = std::fs::read(path)?;
        let sha1 = Sha1::digest(&content).iter().map(|byte| format!("{byte:02x}")).collect();
        Ok(Self { sha1, curseforge: curseforge_fingerprint(&content) })
    }
}

/// MurmurHash2 with seed 1, over the content without its whitespace bytes.
fn curseforge_fingerprint(content: &[u8]) -> u32 {
    const M: u32 = 0x5bd1_e995;
    let content: Vec<u8> = content.iter().copied().filter(|byte| !matches!(byte, 9 | 10 | 13 | 32)).collect();
    let mut hash = 1 ^ content.len() as u32;
    let mut chunks = content.chunks_exact(4);
    for chunk in &mut chunks {
        let mut k = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]).wrapping_mul(M);
        k ^= k >> 24;
        hash = hash.wrapping_mul(M) ^ k.wrapping_mul(M);
    }
    let rest = chunks.remainder();
    if !rest.is_empty() {
        for (index, byte) in rest.iter().enumerate() {
            hash ^= u32::from(*byte) << (8 * index);
        }
        hash = hash.wrapping_mul(M);
    }
    hash ^= hash >> 13;
    hash = hash.wrapping_mul(M);
    hash ^ (hash >> 15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_accepted_however_they_are_typed() {
        let code = code_from([0, 31, 32, 255, 7, 8, 9, 10]);
        assert_eq!(code, "A9A9-HJKL");
        assert_eq!(normalize_code(" a9a9 hjkl"), Some(code.clone()));
        assert_eq!(normalize_code(&code), Some(code));
        for typed in ["", "A9A9-HJK", "A9A9-HJKLM", "A9A9-HJK0", "A9A9-HJKé"] {
            assert_eq!(normalize_code(typed), None, "{typed}");
        }
    }

    #[test]
    fn the_curseforge_fingerprint_ignores_whitespace() {
        // Values from an independent implementation.
        assert_eq!(curseforge_fingerprint(b""), 1540447798);
        assert_eq!(curseforge_fingerprint(b"hello world!"), 2198441259);
        assert_eq!(curseforge_fingerprint(b"hel\tlo\r\nworld!"), 2198441259);
    }
}
