//! Personal files live in a Cloudflare R2 bucket. Launchers send and fetch them there directly,
//! with links that we sign, so our key stays here and no file passes through this server.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use reqwest::{Client, StatusCode, Url, header};
use rusty_s3::actions::{DeleteObject, GetObject, HeadObject, PutObject, S3Action};
use rusty_s3::{Bucket, Credentials, UrlStyle};
use sha2::{Digest as _, Sha256};

use crate::store::{hex, random_token};

const LINK_LIFE: Duration = Duration::from_secs(3600);

pub struct Storage {
    http: Client,
    bucket: Bucket,
    key: Credentials,
}

impl Storage {
    pub fn new(endpoint: &str, bucket: String, key_id: String, secret: String) -> anyhow::Result<Self> {
        let endpoint = Url::parse(endpoint).context("R2_ENDPOINT must look like https://<account id>.r2.cloudflarestorage.com")?;
        Ok(Self {
            http: Client::builder().timeout(Duration::from_secs(30)).build()?,
            bucket: Bucket::new(endpoint, UrlStyle::Path, bucket, "auto")?,
            key: Credentials::new(key_id, secret),
        })
    }

    /// A link that accepts this exact file only, and the headers to send with it.
    // ponytail: one request per file, so 5 GB at most. Use multipart uploads if an event needs more.
    pub fn upload_link(&self, sha256: &str, size: u64) -> (String, BTreeMap<String, String>) {
        let bytes: Vec<u8> =
            (0..sha256.len()).step_by(2).filter_map(|at| u8::from_str_radix(sha256.get(at..at + 2)?, 16).ok()).collect();
        let headers = BTreeMap::from([
            ("content-length".to_owned(), size.to_string()),
            ("x-amz-checksum-sha256".to_owned(), BASE64_STANDARD.encode(bytes)),
        ]);
        let object = object(sha256);
        let mut action = PutObject::new(&self.bucket, Some(&self.key), &object);
        for (name, value) in &headers {
            action.headers_mut().insert(name.as_str(), value.as_str());
        }
        (action.sign(LINK_LIFE).into(), headers)
    }

    pub fn download_link(&self, sha256: &str) -> String {
        let object = object(sha256);
        let mut action = GetObject::new(&self.bucket, Some(&self.key), &object);
        // Never displayed by a browser, whatever an organiser uploaded.
        action.query_mut().insert("response-content-disposition", "attachment");
        action.query_mut().insert("response-content-type", "application/octet-stream");
        action.sign(LINK_LIFE).into()
    }

    /// The size of a stored file, or `None` if it is not there.
    pub async fn size(&self, sha256: &str) -> anyhow::Result<Option<u64>> {
        let object = object(sha256);
        let link = HeadObject::new(&self.bucket, Some(&self.key), &object).sign(LINK_LIFE);
        let reply = self.http.head(link).send().await.map_err(reqwest::Error::without_url)?;
        if reply.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        ensure!(reply.status().is_success(), "R2 answered {}", reply.status());
        let size = reply.headers().get(header::CONTENT_LENGTH).context("R2 did not give the size")?;
        Ok(Some(size.to_str()?.parse()?))
    }

    pub async fn delete(&self, sha256: &str) -> anyhow::Result<()> {
        let object = object(sha256);
        let link = DeleteObject::new(&self.bucket, Some(&self.key), &object).sign(LINK_LIFE);
        let reply = self.http.delete(link).send().await.map_err(reqwest::Error::without_url)?;
        ensure!(reply.status().is_success(), "R2 answered {}", reply.status());
        Ok(())
    }

    /// Tries the real bucket: the right file must pass, and any other must be refused.
    pub async fn check(&self) -> anyhow::Result<()> {
        let (good, wrong) = (random_token(), random_token());
        let sha256 = hex(&Sha256::digest(&good));
        let result = self.try_files(&sha256, good, wrong).await;
        self.delete(&sha256).await.context("deleting the test file")?;
        result?;
        ensure!(self.size(&sha256).await?.is_none(), "the test file is still there after its deletion");
        Ok(())
    }

    async fn try_files(&self, sha256: &str, good: String, wrong: String) -> anyhow::Result<()> {
        let longer = format!("{good}!");
        for (what, body) in [("another file", wrong), ("a longer file", longer)] {
            let status = self.send(sha256, good.len() as u64, body).await?;
            ensure!(status.is_client_error(), "R2 accepted {what} ({status})");
            println!("refused {what}: {status}");
        }
        let status = self.send(sha256, good.len() as u64, good.clone()).await?;
        ensure!(status.is_success(), "R2 refused the right file ({status})");
        ensure!(self.size(sha256).await? == Some(good.len() as u64), "R2 reports a wrong size");
        let reply = self.http.get(self.download_link(sha256)).send().await.map_err(reqwest::Error::without_url)?;
        ensure!(reply.text().await? == good, "the file came back different");
        println!("the right file went up and came back");
        Ok(())
    }

    async fn send(&self, sha256: &str, size: u64, body: String) -> anyhow::Result<StatusCode> {
        let (url, mut headers) = self.upload_link(sha256, size);
        // The real length, as a cheating client would send it.
        headers.insert("content-length".into(), body.len().to_string());
        let request = headers.iter().fold(self.http.put(url), |request, (name, value)| request.header(name, value));
        Ok(request.body(body).send().await.map_err(reqwest::Error::without_url)?.status())
    }
}

fn object(sha256: &str) -> String {
    format!("files/{sha256}")
}
