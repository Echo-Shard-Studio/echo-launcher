//! The outside services: Mojang for accounts, Modrinth and CurseForge for mods.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, ensure};
use echo_shared::api::Fingerprint;
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use serde_json::json;

const MINECRAFT_ON_CURSEFORGE: u32 = 432;
const CURSEFORGE_SHA1: u32 = 1;

pub struct Upstream {
    http: Client,
    /// Follows redirects only inside CurseForge's own network: requests carry our key.
    curseforge_files: Client,
    curseforge_key: Option<String>,
    pub mojang_api: String,
    pub mojang_sessions: String,
    pub modrinth: String,
    pub curseforge: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
}

pub enum CurseForge {
    Available(String),
    /// The author does not allow downloads outside CurseForge.
    Blocked,
}

impl Upstream {
    pub fn new(curseforge_key: Option<String>) -> anyhow::Result<Self> {
        let agent = concat!("echo-launcher-server/", env!("CARGO_PKG_VERSION"));
        let builder = || Client::builder().user_agent(agent).connect_timeout(std::time::Duration::from_secs(10));
        let policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() < 5 && is_curseforge_file(attempt.url()) { attempt.follow() } else { attempt.stop() }
        });
        Ok(Self {
            http: builder().timeout(std::time::Duration::from_secs(30)).build()?,
            curseforge_files: builder().read_timeout(std::time::Duration::from_secs(30)).redirect(policy).build()?,
            curseforge_key,
            mojang_api: "https://api.mojang.com".into(),
            mojang_sessions: "https://sessionserver.mojang.com".into(),
            modrinth: "https://api.modrinth.com".into(),
            curseforge: "https://api.curseforge.com".into(),
        })
    }

    pub fn has_curseforge(&self) -> bool {
        self.curseforge_key.is_some()
    }

    pub async fn account(&self, name: &str) -> anyhow::Result<Option<Account>> {
        ensure!(is_minecraft_name(name), "{name:?} is not a Minecraft name");
        let reply = self.http.get(format!("{}/users/profiles/minecraft/{name}", self.mojang_api)).send().await?;
        match reply.status() {
            StatusCode::NOT_FOUND | StatusCode::NO_CONTENT => Ok(None),
            _ => Ok(Some(reply.error_for_status()?.json().await?)),
        }
    }

    /// The account that just told Mojang it is joining `server_id`, if `username` really did.
    pub async fn joined(&self, username: &str, server_id: &str) -> anyhow::Result<Option<Account>> {
        if !is_minecraft_name(username) {
            return Ok(None);
        }
        let mut url = Url::parse(&format!("{}/session/minecraft/hasJoined", self.mojang_sessions))?;
        url.query_pairs_mut().append_pair("username", username).append_pair("serverId", server_id);
        let reply = self.http.get(url).send().await?;
        match reply.status() {
            StatusCode::NO_CONTENT | StatusCode::FORBIDDEN => Ok(None),
            _ => Ok(Some(reply.error_for_status()?.json().await?)),
        }
    }

    /// Download addresses of the files Modrinth hosts, by SHA-1.
    pub async fn modrinth(&self, sha1: &BTreeSet<&str>) -> anyhow::Result<BTreeMap<String, String>> {
        #[derive(Deserialize)]
        struct Version {
            files: Vec<File>,
        }
        #[derive(Deserialize)]
        struct File {
            hashes: BTreeMap<String, String>,
            url: String,
        }
        if sha1.is_empty() {
            return Ok(BTreeMap::new());
        }
        let versions: BTreeMap<String, Version> = self
            .http
            .post(format!("{}/v2/version_files", self.modrinth))
            .json(&json!({ "algorithm": "sha1", "hashes": sha1 }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .context("Modrinth sent an unexpected answer")?;
        Ok(versions
            .into_values()
            .flat_map(|version| version.files)
            .filter(|file| file.url.starts_with("https://cdn.modrinth.com/"))
            .filter_map(|file| Some((file.hashes.get("sha1")?.clone(), file.url)))
            .filter(|(hash, _)| sha1.contains(hash.as_str()))
            .collect())
    }

    /// What CurseForge knows about these files, by SHA-1.
    pub async fn curseforge(&self, files: &[&Fingerprint]) -> anyhow::Result<BTreeMap<String, CurseForge>> {
        #[derive(Deserialize)]
        struct Reply {
            data: Matches,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Matches {
            exact_matches: Vec<Match>,
        }
        #[derive(Deserialize)]
        struct Match {
            file: File,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct File {
            hashes: Vec<Hash>,
            download_url: Option<String>,
        }
        #[derive(Deserialize)]
        struct Hash {
            value: String,
            algo: u32,
        }
        let Some(key) = self.curseforge_key.as_ref().filter(|_| !files.is_empty()) else { return Ok(BTreeMap::new()) };
        let fingerprints: Vec<u32> = files.iter().map(|file| file.curseforge).collect();
        let reply: Reply = self
            .http
            .post(format!("{}/v1/fingerprints/{MINECRAFT_ON_CURSEFORGE}", self.curseforge))
            .header("x-api-key", key)
            .json(&json!({ "fingerprints": fingerprints }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .context("CurseForge sent an unexpected answer")?;
        let mut known = BTreeMap::new();
        for Match { file } in reply.data.exact_matches {
            // A fingerprint is only 32 bits: the SHA-1 must agree too.
            let sha1 = file.hashes.into_iter().find(|hash| hash.algo == CURSEFORGE_SHA1).map(|hash| hash.value);
            let Some(sha1) = sha1.filter(|sha1| files.iter().any(|file| file.sha1 == *sha1)) else { continue };
            let source = match file.download_url.filter(|url| !url.is_empty()) {
                Some(url) => {
                    ensure!(Url::parse(&url).is_ok_and(|url| is_curseforge_file(&url)), "unexpected CurseForge address {url}");
                    CurseForge::Available(url)
                }
                None => CurseForge::Blocked,
            };
            known.insert(sha1, source);
        }
        Ok(known)
    }

    /// Opens a CurseForge download with our key, which players must never see.
    pub async fn curseforge_file(&self, url: &str) -> anyhow::Result<reqwest::Response> {
        let url = Url::parse(url)?;
        ensure!(is_curseforge_file(&url), "not a CurseForge file");
        let key = self.curseforge_key.as_ref().context("no CurseForge key")?;
        let reply = self.curseforge_files.get(url).header("x-api-key", key).send().await?.error_for_status()?;
        // A redirect we refused to follow is not an error for reqwest.
        ensure!(reply.status() == StatusCode::OK, "CurseForge answered {}", reply.status());
        Ok(reply)
    }
}

fn is_curseforge_file(url: &Url) -> bool {
    url.scheme() == "https" && url.port().is_none() && url.host_str().is_some_and(|host| host.ends_with(".forgecdn.net"))
}

fn is_minecraft_name(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_key_only_goes_to_curseforge() {
        for (url, expected) in [
            ("https://edge.forgecdn.net/files/1/2/a.jar", true),
            ("https://mediafilez.forgecdn.net/files/1/2/a.jar", true),
            ("http://edge.forgecdn.net/a.jar", false),
            ("https://edge.forgecdn.net:8443/a.jar", false),
            ("https://evilforgecdn.net/a.jar", false),
            ("https://edge.forgecdn.net.evil.com/a.jar", false),
            ("https://edge.forgecdn.net@evil.com/a.jar", false),
        ] {
            assert_eq!(is_curseforge_file(&Url::parse(url).unwrap()), expected, "{url}");
        }
    }
}
