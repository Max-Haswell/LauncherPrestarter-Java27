use crate::config::JAVA_FEATURE_VERSION;
use anyhow::{bail, Context, Result};
use reqwest::blocking::{Client, Response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    time::Duration,
};

/// Description of the Java build published on our server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: String,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
}

impl Manifest {
    pub fn validate(&self) -> Result<()> {
        let feature = self.version.split(['.', '+', '-', '_']).next();
        if feature.and_then(|v| v.parse::<u32>().ok()) != Some(JAVA_FEATURE_VERSION) {
            bail!("Server offers Java {}, but Java {JAVA_FEATURE_VERSION} is required", self.version);
        }
        // The version becomes a part of a folder name.
        if !self.version.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b)) {
            bail!("Invalid Java version: {}", self.version);
        }
        if self.filename.contains(['/', '\\', ':', '?', '#'])
            || !(self.filename.ends_with(".zip") || self.filename.ends_with(".tar.gz"))
        {
            bail!("Invalid Java archive name: {}", self.filename);
        }
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("Invalid SHA-256 in Java manifest");
        }
        Ok(())
    }
}

fn get(url: &str, timeout: Option<Duration>) -> Result<Response> {
    let mut builder = Client::builder().connect_timeout(Duration::from_secs(5));
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    // Without an explicit timeout the blocking client limits every single read to 30 seconds.
    builder
        .build()?
        .get(url)
        .send()
        .and_then(Response::error_for_status)
        .with_context(|| format!("Request failed: {url}"))
}

pub fn fetch_manifest(base_url: &str, platform: &str, timeout: Duration) -> Result<Manifest> {
    let url = format!("{base_url}/{platform}.json");
    let manifest: Manifest = serde_json::from_reader(get(&url, Some(timeout))?)
        .with_context(|| format!("Invalid Java manifest: {url}"))?;
    manifest.validate()?;
    Ok(manifest)
}

/// Download the archive and verify its size and checksum.
pub fn download_file(
    base_url: &str,
    manifest: &Manifest,
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    let mut response = get(&format!("{base_url}/{}", manifest.filename), None)?;
    let mut file = File::create(dest)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut downloaded: u64 = 0;

    loop {
        let n = response.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        downloaded += n as u64;
        if downloaded > manifest.size {
            bail!("Downloaded file is larger than expected");
        }
        file.write_all(&buffer[..n])?;
        hasher.update(&buffer[..n]);
        progress(downloaded, manifest.size);
    }

    if downloaded != manifest.size {
        bail!("Download is incomplete: {downloaded} of {} bytes", manifest.size);
    }
    if !format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(&manifest.sha256) {
        bail!("Checksum mismatch: the downloaded Java archive is damaged");
    }
    Ok(())
}
