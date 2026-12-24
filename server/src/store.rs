//! Everything the server keeps: a SQLite database and a folder of files named by SHA-256.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use echo_shared::Pack;
use echo_shared::api::{EventInfo, ManagedEvent, code_from};
use rusqlite::{Connection, OptionalExtension as _, Row, params};
use sha2::{Digest as _, Sha256};

use crate::sources::Account;

const KEPT_VERSIONS: u64 = 5;
const SESSION_SECONDS: i64 = 12 * 3600;

pub struct Store {
    // ponytail: one connection behind a lock; every query is short. Add a pool if it ever queues.
    db: Mutex<Connection>,
    files: PathBuf,
}

pub struct StoredEvent {
    pub owner: Account,
    pub info: EventInfo,
    pub disabled: bool,
    pub pack: Option<Pack>,
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug)]
pub enum StoreError {
    Database(rusqlite::Error),
    File(io::Error),
    Json(serde_json::Error),
    QuotaExceeded,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Database(error) => write!(f, "database: {error}"),
            Self::File(error) => write!(f, "file: {error}"),
            Self::Json(error) => write!(f, "stored data: {error}"),
            Self::QuotaExceeded => write!(f, "this event has no room left for this file"),
        }
    }
}
impl std::error::Error for StoreError {}
impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}
impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::File(error)
    }
}
impl From<serde_json::Error> for StoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl Store {
    pub fn open(folder: &Path) -> Result<Self> {
        let files = folder.join("files");
        fs::create_dir_all(&files)?;
        let db = Connection::open(folder.join("echo.db"))?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS allowed (id TEXT PRIMARY KEY, name TEXT NOT NULL) STRICT;
             CREATE TABLE IF NOT EXISTS sessions (token_hash TEXT PRIMARY KEY, account TEXT NOT NULL, expires INTEGER NOT NULL) STRICT;
             CREATE TABLE IF NOT EXISTS events (
                 code TEXT PRIMARY KEY, owner TEXT NOT NULL, owner_name TEXT NOT NULL, info TEXT NOT NULL,
                 disabled INTEGER NOT NULL DEFAULT 0, installs INTEGER NOT NULL DEFAULT 0) STRICT;
             CREATE TABLE IF NOT EXISTS organisers (
                 code TEXT NOT NULL REFERENCES events, account TEXT NOT NULL, PRIMARY KEY (code, account)) STRICT;
             CREATE TABLE IF NOT EXISTS versions (
                 code TEXT NOT NULL REFERENCES events, version INTEGER NOT NULL, pack TEXT NOT NULL, PRIMARY KEY (code, version)) STRICT;
             CREATE TABLE IF NOT EXISTS uploads (
                 code TEXT NOT NULL REFERENCES events, sha256 TEXT NOT NULL, size INTEGER NOT NULL, PRIMARY KEY (code, sha256)) STRICT;
             CREATE TABLE IF NOT EXISTS curseforge (sha1 TEXT PRIMARY KEY, url TEXT NOT NULL) STRICT;",
        )?;
        Ok(Self { db: Mutex::new(db), files })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        // A panic cannot leave SQLite half-written: open transactions roll back.
        self.db.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // --- Accounts

    pub fn allow(&self, account: &Account) -> Result<()> {
        self.db().execute("INSERT OR REPLACE INTO allowed (id, name) VALUES (?1, ?2)", params![account.id, account.name])?;
        Ok(())
    }

    pub fn disallow(&self, name: &str) -> Result<bool> {
        Ok(self.db().execute("DELETE FROM allowed WHERE name = ?1 COLLATE NOCASE", [name])? > 0)
    }

    pub fn allowed(&self) -> Result<Vec<Account>> {
        let db = self.db();
        let mut query = db.prepare("SELECT id, name FROM allowed ORDER BY name")?;
        Ok(query.query_map([], account)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn is_allowed(&self, id: &str) -> Result<bool> {
        Ok(self.db().query_row("SELECT EXISTS (SELECT 1 FROM allowed WHERE id = ?1)", [id], |row| row.get(0))?)
    }

    pub fn open_session(&self, account: &Account) -> Result<String> {
        let token = random_token();
        let db = self.db();
        db.execute("DELETE FROM sessions WHERE expires < ?1", [now()])?;
        // Names change; the id does not.
        db.execute("UPDATE allowed SET name = ?2 WHERE id = ?1", params![account.id, account.name])?;
        db.execute(
            "INSERT INTO sessions (token_hash, account, expires) VALUES (?1, ?2, ?3)",
            params![hash(&token), account.id, now() + SESSION_SECONDS],
        )?;
        Ok(token)
    }

    /// The account behind a session token, as long as it is still on the list.
    pub fn session(&self, token: &str) -> Result<Option<Account>> {
        Ok(self
            .db()
            .query_row(
                "SELECT allowed.id, allowed.name FROM sessions JOIN allowed ON allowed.id = sessions.account
                 WHERE token_hash = ?1 AND expires >= ?2",
                params![hash(token), now()],
                account,
            )
            .optional()?)
    }

    // --- Events

    pub fn create_event(&self, owner: &Account, info: &EventInfo) -> Result<String> {
        let info = serde_json::to_string(info)?;
        loop {
            let code = code_from(random());
            let added = self.db().execute(
                "INSERT OR IGNORE INTO events (code, owner, owner_name, info) VALUES (?1, ?2, ?3, ?4)",
                params![code, owner.id, owner.name, info],
            )?;
            if added == 1 {
                return Ok(code);
            }
        }
    }

    pub fn event(&self, code: &str) -> Result<Option<StoredEvent>> {
        let row = self
            .db()
            .query_row(
                "SELECT owner, owner_name, info, disabled,
                        (SELECT pack FROM versions WHERE versions.code = events.code ORDER BY version DESC LIMIT 1)
                 FROM events WHERE code = ?1",
                [code],
                |row| Ok((account(row)?, row.get::<_, String>(2)?, row.get(3)?, row.get::<_, Option<String>>(4)?)),
            )
            .optional()?;
        let Some((owner, info, disabled, pack)) = row else { return Ok(None) };
        Ok(Some(StoredEvent {
            owner,
            info: serde_json::from_str(&info)?,
            disabled,
            pack: pack.map(|pack| serde_json::from_str(&pack)).transpose()?,
        }))
    }

    pub fn is_organiser(&self, code: &str, id: &str) -> Result<bool> {
        Ok(self.db().query_row(
            "SELECT EXISTS (SELECT 1 FROM organisers WHERE code = ?1 AND account = ?2)",
            [code, id],
            |row| row.get(0),
        )?)
    }

    pub fn managed_by(&self, id: &str) -> Result<Vec<ManagedEvent>> {
        let db = self.db();
        let mut events = db.prepare(
            "SELECT code, info, owner = ?1, disabled, installs FROM events
             WHERE owner = ?1 OR code IN (SELECT code FROM organisers WHERE account = ?1) ORDER BY rowid DESC",
        )?;
        let mut versions = db.prepare("SELECT version FROM versions WHERE code = ?1 ORDER BY version DESC")?;
        let mut organisers = db.prepare(
            "SELECT name FROM organisers JOIN allowed ON allowed.id = organisers.account WHERE code = ?1 ORDER BY name",
        )?;
        let rows: Vec<(String, String, bool, bool, u64)> = events
            .query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows.into_iter()
            .map(|(code, info, is_owner, disabled, installs)| {
                Ok(ManagedEvent {
                    info: serde_json::from_str(&info)?,
                    is_owner,
                    disabled,
                    installs,
                    versions: versions.query_map([&code], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?,
                    organisers: organisers.query_map([&code], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?,
                    code,
                })
            })
            .collect()
    }

    pub fn set_info(&self, code: &str, info: &EventInfo) -> Result<()> {
        self.db().execute("UPDATE events SET info = ?2 WHERE code = ?1", params![code, serde_json::to_string(info)?])?;
        Ok(())
    }

    pub fn set_disabled(&self, code: &str, disabled: bool) -> Result<()> {
        self.db().execute("UPDATE events SET disabled = ?2 WHERE code = ?1", params![code, disabled])?;
        Ok(())
    }

    pub fn count_install(&self, code: &str) -> Result<()> {
        self.db().execute("UPDATE events SET installs = installs + 1 WHERE code = ?1 AND disabled = 0", [code])?;
        Ok(())
    }

    /// False if nobody on the allowlist has that name.
    pub fn add_organiser(&self, code: &str, name: &str) -> Result<bool> {
        let db = self.db();
        let id: Option<String> =
            db.query_row("SELECT id FROM allowed WHERE name = ?1 COLLATE NOCASE", [name], |row| row.get(0)).optional()?;
        let Some(id) = id else { return Ok(false) };
        db.execute("INSERT OR IGNORE INTO organisers (code, account) VALUES (?1, ?2)", [code, &id])?;
        Ok(true)
    }

    pub fn remove_organiser(&self, code: &str, name: &str) -> Result<()> {
        self.db().execute(
            "DELETE FROM organisers WHERE code = ?1 AND account IN (SELECT id FROM allowed WHERE name = ?2 COLLATE NOCASE)",
            [code, name],
        )?;
        Ok(())
    }

    // --- Packs and files

    pub fn pack(&self, code: &str, version: u64) -> Result<Option<Pack>> {
        let pack: Option<String> = self
            .db()
            .query_row("SELECT pack FROM versions WHERE code = ?1 AND version = ?2", params![code, version], |row| row.get(0))
            .optional()?;
        Ok(pack.map(|pack| serde_json::from_str(&pack)).transpose()?)
    }

    /// Saves `pack` as the newest version, then drops old versions and the files only they used.
    pub fn publish(&self, code: &str, mut pack: Pack) -> Result<u64> {
        let mut db = self.db();
        let transaction = db.transaction()?;
        let version: u64 =
            transaction.query_row("SELECT COALESCE(MAX(version), 0) + 1 FROM versions WHERE code = ?1", [code], |row| row.get(0))?;
        pack.version = version;
        transaction.execute(
            "INSERT INTO versions (code, version, pack) VALUES (?1, ?2, ?3)",
            params![code, version, serde_json::to_string(&pack)?],
        )?;
        transaction.execute(
            "DELETE FROM versions WHERE code = ?1 AND version <= ?2",
            params![code, version.saturating_sub(KEPT_VERSIONS)],
        )?;

        let texts = |sql: &str| -> Result<Vec<String>> {
            Ok(transaction.prepare(sql)?.query_map([code], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
        };
        let mut used = BTreeSet::new();
        for pack in texts("SELECT pack FROM versions WHERE code = ?1")? {
            used.extend(serde_json::from_str::<Pack>(&pack)?.files.into_iter().map(|file| file.sha256));
        }
        for info in texts("SELECT info FROM events WHERE code = ?1")? {
            used.extend(serde_json::from_str::<EventInfo>(&info)?.banner);
        }
        let mut orphans = Vec::new();
        for sha256 in texts("SELECT sha256 FROM uploads WHERE code = ?1")? {
            if used.contains(&sha256) {
                continue;
            }
            transaction.execute("DELETE FROM uploads WHERE code = ?1 AND sha256 = ?2", [code, &sha256])?;
            let shared: bool =
                transaction.query_row("SELECT EXISTS (SELECT 1 FROM uploads WHERE sha256 = ?1)", [&sha256], |row| row.get(0))?;
            if !shared {
                orphans.push(sha256);
            }
        }
        transaction.commit()?;
        // Still holding the lock, so no upload can claim one of these files meanwhile.
        for sha256 in orphans {
            if let Err(error) = fs::remove_file(self.file(&sha256)) {
                tracing::warn!("could not delete the unused file {sha256}: {error}");
            }
        }
        Ok(version)
    }

    pub fn has_upload(&self, code: &str, sha256: &str) -> Result<bool> {
        Ok(self.db().query_row(
            "SELECT EXISTS (SELECT 1 FROM uploads WHERE code = ?1 AND sha256 = ?2)",
            [code, sha256],
            |row| row.get(0),
        )?)
    }

    pub fn used_space(&self, code: &str) -> Result<u64> {
        Ok(self.db().query_row("SELECT COALESCE(SUM(size), 0) FROM uploads WHERE code = ?1", [code], |row| row.get(0))?)
    }

    /// Takes ownership of a checked file sitting in the same folder tree.
    pub fn add_upload(&self, code: &str, sha256: &str, size: u64, received: &Path, quota: u64) -> Result<()> {
        let db = self.db();
        let used: u64 = db.query_row(
            "SELECT COALESCE(SUM(size), 0) FROM uploads WHERE code = ?1 AND sha256 <> ?2",
            [code, sha256],
            |row| row.get(0),
        )?;
        if used + size > quota {
            return Err(StoreError::QuotaExceeded);
        }
        fs::rename(received, self.file(sha256))?;
        db.execute("INSERT OR REPLACE INTO uploads (code, sha256, size) VALUES (?1, ?2, ?3)", params![code, sha256, size])?;
        Ok(())
    }

    pub fn file(&self, sha256: &str) -> PathBuf {
        self.files.join(sha256)
    }

    /// A name for a file being received; leftovers never look like a finished file.
    pub fn incoming_file(&self) -> PathBuf {
        self.files.join(format!("{}.part", random_token()))
    }

    /// Drops uploads cut short by a restart. Call before accepting new ones.
    pub fn clear_incoming(&self) -> Result<()> {
        for entry in fs::read_dir(&self.files)? {
            let path = entry?.path();
            if path.extension().is_some_and(|extension| extension == "part") {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    pub fn remember_curseforge(&self, sha1: &str, url: &str) -> Result<()> {
        self.db().execute("INSERT OR REPLACE INTO curseforge (sha1, url) VALUES (?1, ?2)", [sha1, url])?;
        Ok(())
    }

    pub fn curseforge_url(&self, sha1: &str) -> Result<Option<String>> {
        Ok(self.db().query_row("SELECT url FROM curseforge WHERE sha1 = ?1", [sha1], |row| row.get(0)).optional()?)
    }
}

fn account(row: &Row) -> rusqlite::Result<Account> {
    Ok(Account { id: row.get(0)?, name: row.get(1)? })
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs() as i64)
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system has no source of randomness");
    bytes
}

pub fn random_token() -> String {
    hex(&random::<20>())
}

/// Tokens are stored hashed, so a leaked database opens no session.
fn hash(token: &str) -> String {
    hex(&Sha256::digest(token))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
