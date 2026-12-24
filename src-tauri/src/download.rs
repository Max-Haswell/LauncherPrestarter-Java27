use crate::config::JAVA_FEATURE_VERSION;
use anyhow::{bail, Context, Result};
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

pub fn fetch_manifest(base_url: &str, platform: &str, timeout: Duration) -> Result<Manifest> {
    let url = format!("{base_url}/{platform}.json");
    let manifest: Manifest = serde_json::from_reader(get(&url, Some(timeout), 0)?)
        .with_context(|| format!("Invalid Java manifest: {url}"))?;
    manifest.validate()?;
    Ok(manifest)
}

const ATTEMPTS: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Download the archive and verify its size and checksum.
/// An interrupted download is continued from the bytes already in `dest`.
pub fn download_file(
    base_url: &str,
    manifest: &Manifest,
    dest: &Path,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    let url = format!("{base_url}/{}", manifest.filename);
    let mut file = open_partial(dest)?;
    let mut attempt = 1;
    loop {
        match download_attempt(&url, manifest, &mut file, progress) {
            Err(e) if attempt < ATTEMPTS => {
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
