//! The Microsoft refresh token, kept only in the OS keyring
//! (Windows Credential Manager, Linux Secret Service). Never in a file.

use keyring::{Entry, Error};
use lighty_launcher::auth::{ExposeSecret, SecretString};

const SERVICE: &str = "EchoLauncher";
const USER: &str = "microsoft-refresh-token";

pub fn load() -> Result<Option<SecretString>, Error> {
    load_from(&Entry::new(SERVICE, USER)?)
}

pub fn save(token: &SecretString) -> Result<(), Error> {
    save_to(&Entry::new(SERVICE, USER)?, token)
}

pub fn clear() -> Result<(), Error> {
    clear_from(&Entry::new(SERVICE, USER)?)
}

// Stored as bytes: Windows caps a credential at 2560 bytes and would store a
// password as UTF-16, halving the room for the token.
fn save_to(entry: &Entry, token: &SecretString) -> Result<(), Error> {
    entry.set_secret(token.expose_secret().as_bytes())
}

fn load_from(entry: &Entry) -> Result<Option<SecretString>, Error> {
    match entry.get_secret() {
        // An unreadable token is as good as none: the player signs in again.
        Ok(bytes) => Ok(String::from_utf8(bytes).ok().map(SecretString::from)),
        Err(Error::NoEntry) => Ok(None),
        Err(error) => Err(error),
    }
}

fn clear_from(entry: &Entry) -> Result<(), Error> {
    match entry.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a real, unlocked keyring: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn the_token_survives_a_round_trip_and_a_clear() {
        let entry = Entry::new("EchoLauncherTest", "round-trip").unwrap();
        let token = SecretString::from("é-token-".repeat(200));
        save_to(&entry, &token).unwrap();
        assert_eq!(load_from(&entry).unwrap().unwrap().expose_secret(), token.expose_secret());
        clear_from(&entry).unwrap();
        assert!(load_from(&entry).unwrap().is_none());
        clear_from(&entry).unwrap();
    }
}
