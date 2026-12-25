use crate::config::JAVA_FEATURE_VERSION;
use anyhow::{anyhow, bail, Context, Result};
use aws_lc_rs::signature::{UnparsedPublicKey, ED25519};
use reqwest::{
    blocking::{Client, Response},
    header::{CONTENT_RANGE, RANGE},
    StatusCode,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    thread,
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

/// `offset` above zero asks the server for the rest of the file only.
fn get(url: &str, timeout: Option<Duration>, offset: u64) -> Result<Response> {
    let mut builder = Client::builder().connect_timeout(Duration::from_secs(5));
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    // Without an explicit timeout the blocking client limits every single read to 30 seconds.
    let mut request = builder.build()?.get(url);
    if offset > 0 {
        request = request.header(RANGE, format!("bytes={offset}-"));
    }
    request
        .send()
        .and_then(Response::error_for_status)
        .with_context(|| format!("Request failed: {url}"))
}

/// The manifest from the first server that has a valid one, and the number of that server.
/// An empty `public_key` means that signatures are not required.
#[cfg(test)]
pub mod pretend {
    use super::Manifest;
    /// The answer of a pretend server: `None` means it is not reachable.
    pub static OFFER: std::sync::Mutex<Option<(Manifest, Vec<u8>)>> = std::sync::Mutex::new(None);
    pub static REQUESTS: std::sync::Mutex<u32> = std::sync::Mutex::new(0);
    /// What `download_file` pretended to be interrupted with, if anything.
    pub static INTERRUPTED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
}

pub fn fetch_manifest(
    base_urls: &[&str],
    platform: &str,
    timeout: Duration,
    public_key: &str,
) -> Result<(Manifest, usize)> {
    #[cfg(test)]
    {
        let _ = (timeout, public_key);
        if !crate::config::pretend_server() {
            return real_fetch_manifest(base_urls, platform, timeout, public_key);
        }
        *pretend::REQUESTS.lock().unwrap() += 1;
        return match pretend::OFFER.lock().unwrap().as_ref() {
            Some((manifest, _)) => Ok((manifest.clone(), 0)),
            None => Err(anyhow!("Request failed: {}/{} is not reachable", base_urls.first().unwrap_or(&""), platform)),
        };
    }
    #[allow(unreachable_code)]
    real_fetch_manifest(base_urls, platform, timeout, public_key)
}

fn real_fetch_manifest(base_urls: &[&str], platform: &str, timeout: Duration, public_key: &str) -> Result<(Manifest, usize)> {
    let mut error = anyhow!("No server address");
    for (index, base_url) in base_urls.iter().enumerate() {
        match fetch_one(&format!("{base_url}/{platform}.json"), timeout, public_key) {
            Ok(manifest) => return Ok((manifest, index)),
            Err(e) => error = e,
        }
    }
    Err(error)
}

fn fetch_one(url: &str, timeout: Duration, public_key: &str) -> Result<Manifest> {
    let body = get(url, Some(timeout), 0)?.bytes()?;
    if !public_key.is_empty() {
        let signature = get(&format!("{url}.sig"), Some(timeout), 0)
            .and_then(|response| Ok(response.text()?))
            .context("Cannot get the manifest signature")?;
        verify_signature(public_key, &body, &signature)?;
    }
    let manifest: Manifest =
        serde_json::from_slice(&body).with_context(|| format!("Invalid Java manifest: {url}"))?;
    manifest.validate()?;
    Ok(manifest)
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim().as_bytes();
    if text.len() % 2 != 0 {
        return None;
    }
    text.chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

fn verify_signature(public_key: &str, message: &[u8], signature: &str) -> Result<()> {
    let (Some(key), Some(signature)) = (from_hex(public_key), from_hex(signature)) else {
        bail!("Wrong manifest signature format");
    };
    UnparsedPublicKey::new(&ED25519, key)
        .verify(message, &signature)
        .map_err(|_| anyhow!("Wrong manifest signature"))
}

const ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Download the archive and verify its size and checksum.
/// An interrupted download is continued from the bytes already in `dest`, also from a mirror.
/// `base_urls` are tried in turn, starting with the first one.
pub fn download_file(
    base_urls: &[&str],
    manifest: &Manifest,
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    #[cfg(test)]
    {
        if !crate::config::pretend_server() {
            return real_download_file(base_urls, manifest, dest, progress);
        }
        let archive = pretend::OFFER
            .lock()
            .unwrap()
            .as_ref()
            .map(|(_, archive)| archive.clone())
            .ok_or_else(|| anyhow!("Request failed: the server is not reachable"))?;
        // A manifest with this checksum stands for a damaged download.
        if manifest.sha256 == "BAD" {
            let _ = std::fs::write(dest, &archive);
            return Err(anyhow!("Checksum mismatch: the downloaded Java archive is damaged"));
        }
        std::fs::write(dest, &archive).with_context(|| format!("Cannot write {}", dest.display()))?;
        progress(manifest.size, manifest.size);
        return Ok(());
    }
    #[allow(unreachable_code)]
    real_download_file(base_urls, manifest, dest, progress)
}

fn real_download_file(
    base_urls: &[&str],
    manifest: &Manifest,
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    let attempts = ATTEMPTS.max(2 * base_urls.len() as u32);
    let mut file = open_partial(dest)?;
    let mut attempt = 1;
    loop {
        let base_url = base_urls[(attempt as usize - 1) % base_urls.len()];
        let url = format!("{base_url}/{}", manifest.filename);
        match download_attempt(&url, manifest, &mut file, progress) {
            Err(e) if attempt < attempts => {
                eprintln!("Download attempt {attempt} failed: {e:#}");
                attempt += 1;
                thread::sleep(RETRY_DELAY);
            }
            result => return result,
        }
    }
}

/// Open the file without truncating it. Only one prestarter may write to it on Windows.
fn open_partial(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        options.share_mode(FILE_SHARE_READ);
    }
    options
        .open(path)
        .with_context(|| format!("Cannot write {}", path.display()))
}

fn restart(file: &mut File) -> Result<()> {
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(())
}

fn download_attempt(
    url: &str,
    manifest: &Manifest,
    file: &mut File,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    let mut hasher = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut downloaded: u64 = 0;

    file.seek(SeekFrom::Start(0))?;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        downloaded += n as u64;
        hasher.update(&buffer[..n]);
    }
    if downloaded > manifest.size {
        restart(file)?;
        hasher = Sha256::new();
        downloaded = 0;
    }

    if downloaded < manifest.size {
        let mut response = get(url, None, downloaded)?;
        if downloaded > 0 {
            let expected = format!("bytes {downloaded}-");
            let resumed = response.status() == StatusCode::PARTIAL_CONTENT
                && response
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with(&expected));
            if !resumed {
                // The server sends the whole file (or something unexpected): start over.
                restart(file)?;
                hasher = Sha256::new();
                downloaded = 0;
                if response.status() == StatusCode::PARTIAL_CONTENT {
                    bail!("Download is incomplete: the server returned a wrong part of the file");
                }
            }
        }
        progress(downloaded, manifest.size);

        loop {
            let n = response.read(&mut buffer).context("Download is incomplete")?;
            if n == 0 {
                break;
            }
            downloaded += n as u64;
            if downloaded > manifest.size {
                restart(file)?;
                bail!("Downloaded file is larger than expected");
            }
            file.write_all(&buffer[..n])?;
            hasher.update(&buffer[..n]);
            progress(downloaded, manifest.size);
        }
    }

    if downloaded != manifest.size {
        bail!("Download is incomplete: {downloaded} of {} bytes", manifest.size);
    }
    if !format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(&manifest.sha256) {
        restart(file)?;
        bail!("Checksum mismatch: the downloaded Java archive is damaged");
    }
    progress(downloaded, manifest.size);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made by scripts/sign-java.py
    const KEY: &str = "1900c744534888d67f01302a3c5b22b9d5f090d2aeae26aa7883941799878fd9";
    const SIGNATURE: &str = "1df4f3e804ce1fbb2983cad245d0299fc98dbda4fc8a471a140ee28badb8e3790751a9eca7d4fa867e287a0b329840ccc9fcd1e4c4d949a2947d9d9b08470004";

    #[test]
    fn checks_the_manifest_signature() {
        assert!(verify_signature(KEY, br#"{"version":"27"}"#, SIGNATURE).is_ok());
        assert!(verify_signature(KEY, br#"{"version":"28"}"#, SIGNATURE).is_err());
        assert!(verify_signature(KEY, br#"{"version":"27"}"#, "00").is_err());
        assert!(verify_signature(KEY, br#"{"version":"27"}"#, "zz").is_err());
    }
}
