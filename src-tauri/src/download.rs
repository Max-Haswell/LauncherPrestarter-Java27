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
    fs::File,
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
        // The version becomes a part of a folder name. Empty components are not Java versions;
        // in particular, do not let `27.0.1.1+` look like a version without build metadata.
        if !self.version.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
            || self.version.split(['.', '+', '-', '_']).any(|part| part.is_empty())
        {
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

/// Whether a URL is allowed by the build-time transport policy.
fn url_allowed(url: &str, allow_http: bool) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| {
        url.scheme() == "https" || (allow_http && url.scheme() == "http")
    })
}

/// A redirect may use plaintext HTTP only when the build explicitly allows it, and never
/// downgrade an HTTPS request to HTTP. Checking only the destination would accidentally allow
/// that downgrade whenever `allow_http` is enabled for a local/test server.
fn redirect_allowed(previous: &reqwest::Url, next: &reqwest::Url, allow_http: bool) -> bool {
    url_allowed(next.as_str(), allow_http)
        && !(previous.scheme() == "https" && next.scheme() == "http")
}

/// Read a small control response without letting a server exhaust memory with an endless body.
fn read_limited(reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("Control response is larger than {limit} bytes");
    }
    Ok(bytes)
}

/// `offset` above zero asks the server for the rest of the file only.
fn get(url: &str, timeout: Option<Duration>, offset: u64) -> Result<Response> {
    let allow_http = env!("PRESTARTER_ALLOW_HTTP") == "1";
    if !url_allowed(url, allow_http) {
        bail!("Unsafe Java server URL: {url}");
    }
    let redirect = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() > 10 {
            attempt.error("too many redirects")
        } else if !attempt
            .previous()
            .last()
            .is_some_and(|previous| redirect_allowed(previous, attempt.url(), allow_http))
        {
            attempt.error("Refusing an insecure Java server redirect")
        } else {
            attempt.follow()
        }
    });
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .redirect(redirect);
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

pub fn fetch_manifest(
    base_urls: &[&str],
    platform: &str,
    timeout: Duration,
    public_key: &str,
) -> Result<(Manifest, usize)> {
    #[cfg(test)]
    {
        if !crate::config::pretend_real_server() {
            let _ = (timeout, public_key);
            crate::config::pretend_request();
            return match crate::config::pretend_offered() {
                Some((manifest, _)) => Ok((manifest, 0)),
                None => Err(anyhow!("Request failed: {}/{} is not reachable", base_urls.first().unwrap_or(&""), platform)),
            };
        }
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

const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 4 * 1024;

fn fetch_one(url: &str, timeout: Duration, public_key: &str) -> Result<Manifest> {
    // Manifests and signatures are small control files. Bound both reads: `.bytes()` and
    // `.text()` otherwise accept an unlimited response from a broken or malicious server.
    let body = read_limited(get(url, Some(timeout), 0)?, MAX_MANIFEST_BYTES)
        .context("Cannot read the Java manifest within the size limit")?;
    if !public_key.is_empty() {
        let signature = read_limited(
            get(&format!("{url}.sig"), Some(timeout), 0)?,
            MAX_SIGNATURE_BYTES,
        )
        .context("Cannot get the manifest signature within the size limit")?;
        let signature = String::from_utf8(signature).context("Manifest signature is not UTF-8")?;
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

/// Download the archive and verify its size and checksum. `keep` true continues an unfinished
/// download in `dest`; false starts from the beginning with a new empty file.
/// An interrupted download is continued from the bytes already in `dest`, also from a mirror.
/// `base_urls` are tried in turn, starting with the first one.
pub fn download_file(
    base_urls: &[&str],
    manifest: &Manifest,
    dest: &Path,
    keep: bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    #[cfg(test)]
    {
        // The checks only ever write into their own scene, or into a folder beside the scene.
        if !crate::config::in_pretend_or_alone() {
            return Err(anyhow!("Cannot write {}", dest.display()));
        }
        // Without `keep` the download starts from the beginning, as it does for real.
        if !keep && crate::config::may_touch(dest.parent().unwrap_or(Path::new(""))) {
            let _ = std::fs::remove_file(dest);
        }
        if !crate::config::pretend_real_server() {
            if !crate::config::may_touch(dest.parent().unwrap_or(Path::new(""))) {
                return Err(anyhow!("Cannot write {}", dest.display()));
            }
            if let Some(reason) = crate::config::pretend_interrupted() {
                return Err(anyhow!(reason));
            }
            let archive = crate::config::pretend_offered()
                .map(|(_, archive)| archive)
                .ok_or_else(|| anyhow!("Request failed: the server is not reachable"))?;
            crate::safe_fs::write(dest, &archive).with_context(|| format!("Cannot write {}", dest.display()))?;
            // The same check as after a real download: size and checksum of what was written.
            #[allow(unused_variables)]
            if let Err(e) = verify_file(dest, manifest) {
                #[cfg(test)]
                if crate::config::may_touch(dest.parent().unwrap_or(Path::new(""))) {
                    let _ = std::fs::remove_file(dest);
                }
                return Err(e);
            }
            progress(manifest.size, manifest.size);
            return Ok(());
        }
    }
    #[allow(unreachable_code)]
    real_download_file(base_urls, manifest, dest, keep, progress)
}

/// The message of a download that does not match the manifest.
pub const DAMAGED: &str = "Checksum mismatch: the downloaded Java archive is damaged";

/// Whether the file on disk is the archive of the manifest: its size and its SHA-256.
pub fn verify_file(path: &Path, manifest: &Manifest) -> Result<()> {
    let mut file = crate::safe_fs::open_read(path).with_context(|| format!("Cannot read {}", path.display()))?;
    verify_file_handle(&mut file, manifest)
}

/// Verify an already opened archive without closing or reopening it.
///
/// The caller must rewind the file before passing it to an archive reader. Keeping the same
/// descriptor for verification and extraction prevents a path replacement between those two
/// operations from substituting different, unverified bytes.
pub(crate) fn verify_file_handle(file: &mut File, manifest: &Manifest) -> Result<()> {
    // Reject an ordinary size mismatch without walking the whole file. The bounded read below
    // still handles a file that grows after this metadata check.
    if file.metadata()?.len() != manifest.size {
        bail!(DAMAGED);
    }
    file.seek(SeekFrom::Start(0))?;
    let read_limit = manifest.size.checked_add(1).ok_or_else(|| anyhow!(DAMAGED))?;
    let (size, hasher) = hash_reader(&mut *file, read_limit)?;
    if size != manifest.size || !format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(&manifest.sha256) {
        bail!(DAMAGED);
    }
    Ok(())
}

/// Hash at most `limit` bytes without allocating the input. The caller chooses `expected + 1`
/// when it needs to distinguish an exact-length input from an oversized one.
fn hash_reader(reader: impl Read, limit: u64) -> Result<(u64, Sha256)> {
    let mut hasher = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut size: u64 = 0;
    let mut limited = reader.take(limit);
    loop {
        let n = limited.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hasher.update(&buffer[..n]);
    }
    Ok((size, hasher))
}

fn real_download_file(
    base_urls: &[&str],
    manifest: &Manifest,
    dest: &Path,
    keep: bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<()> {
    if base_urls.is_empty() {
        bail!("No server address");
    }
    let attempts = ATTEMPTS.max(2 * base_urls.len() as u32);
    // Without `keep` the download starts from the beginning with a new empty file, whatever an
    // earlier run left behind. The file must be readable as well as writable: every attempt
    // hashes the bytes already present before deciding whether to resume them.
    let mut file = open_partial(dest)?;
    if !keep {
        restart(&mut file)?;
    }
    let mut attempt = 1;
    loop {
        // `keep = false` means a genuinely fresh download, including every retry.
        // Otherwise the second attempt would silently resume the partial file left by
        // the first one, despite the player having asked to start over.
        if !keep && attempt > 1 {
            restart(&mut file)?;
        }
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
    // A partial file is written in place so that an interrupted download can be resumed.
    // The shared operation combines no-follow opening with a hard-link check before any write.
    crate::safe_fs::open_resumable(path).with_context(|| format!("Cannot write {}", path.display()))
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
    let mut buffer = [0; 64 * 1024];

    // An oversized stale partial is never useful: truncate it before reading or hashing it.
    if file.metadata()?.len() > manifest.size {
        restart(file)?;
    }
    file.seek(SeekFrom::Start(0))?;
    let read_limit = manifest.size.checked_add(1).ok_or_else(|| anyhow!("Download is too large"))?;
    let (existing, mut hasher) = hash_reader(&mut *file, read_limit)?;
    let mut downloaded = existing;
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
        bail!(DAMAGED);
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

    #[test]
    fn transport_policy_rejects_plaintext_and_redirect_downgrades() {
        assert!(url_allowed("https://java.example.test/jre.tar.gz", false));
        assert!(!url_allowed("http://java.example.test/jre.tar.gz", false));
        assert!(url_allowed("http://127.0.0.1:8080/jre.tar.gz", true));
        assert!(!url_allowed("file:///tmp/jre.tar.gz", true));
        assert!(!url_allowed("not a URL", true));

        let https = reqwest::Url::parse("https://java.example.test/jre.tar.gz").unwrap();
        let plaintext = reqwest::Url::parse("http://java.example.test/jre.tar.gz").unwrap();
        let secure = reqwest::Url::parse("https://mirror.example.test/jre.tar.gz").unwrap();
        assert!(!redirect_allowed(&https, &plaintext, true), "HTTP support must not enable an HTTPS downgrade");
        assert!(redirect_allowed(&https, &secure, false));
        assert!(redirect_allowed(&plaintext, &plaintext, true));
        assert!(!redirect_allowed(&plaintext, &plaintext, false));
    }

    #[test]
    fn control_responses_have_a_hard_size_limit() {
        assert_eq!(read_limited(&b"1234"[..], 4).unwrap(), b"1234");
        let error = read_limited(&b"12345"[..], 4).unwrap_err();
        assert!(error.to_string().contains("larger than 4 bytes"), "{error}");
    }

    #[test]
    fn bounded_hash_reader_stops_at_the_limit() {
        let mut input = std::io::Cursor::new(b"0123456789".to_vec());
        let (size, hasher) = hash_reader(&mut input, 5).unwrap();
        assert_eq!(size, 5);
        assert_eq!(input.position(), 5, "the reader must not consume bytes beyond the limit");
        assert_eq!(format!("{:x}", hasher.finalize()), format!("{:x}", Sha256::digest(b"01234")));
    }

    #[test]
    fn oversized_partial_is_restarted_before_download() {
        use std::{
            fs,
            io::{Read as _, Write as _},
            net::TcpListener,
            thread,
        };

        let body = b"0123456789".to_vec();
        let manifest = Manifest {
            version: "27.0.1.1".into(),
            filename: "jre.tar.gz".into(),
            size: body.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&body)),
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server_body = body.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            let count = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..count]).to_ascii_lowercase();
            assert!(!request.contains("range:"), "an oversized partial must start from byte zero");
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                server_body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&server_body).unwrap();
        });

        let root = std::env::temp_dir().join(format!("prestarter-test-oversized-partial-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let dest = root.join("java.part");
        fs::write(&dest, vec![b'x'; body.len() + 1]).unwrap();
        let result = real_download_file(&[url.as_str()], &manifest, &dest, true, &mut |_, _| {});
        server.join().unwrap();
        let contents = fs::read(&dest).ok();
        fs::remove_dir_all(&root).unwrap();

        result.unwrap();
        assert_eq!(contents.as_deref(), Some(&body[..]));
    }

    #[test]
    fn manifest_fetch_rejects_an_oversized_body() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/linux-amd64.json", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 1024]);
            let body = vec![b' '; (MAX_MANIFEST_BYTES + 1) as usize];
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        });

        let result = fetch_one(&url, Duration::from_secs(2), "");
        server.join().unwrap();
        assert!(result.is_err(), "an oversized manifest must be rejected before JSON parsing");
    }

    #[test]
    fn empty_server_list_is_a_clear_error() {
        let dest = std::env::temp_dir().join(format!("prestarter-test-empty-servers-{}.part", std::process::id()));
        let _ = std::fs::remove_file(&dest);
        let manifest = Manifest {
            version: "27.0.1.1".into(),
            filename: "jre.tar.gz".into(),
            size: 0,
            sha256: "0".repeat(64),
        };
        let error = real_download_file(&[], &manifest, &dest, true, &mut |_, _| {}).unwrap_err();
        assert!(error.to_string().contains("No server address"), "{error}");
        assert!(!dest.exists(), "an invalid request must not create an empty partial file");
    }

    #[cfg(unix)]
    #[test]
    fn partial_download_rejects_a_symbolic_link() {
        let root = std::env::temp_dir().join(format!("prestarter-test-partial-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let outside = root.join("outside");
        let destination = root.join("java.part");
        std::fs::write(&outside, b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, &destination).unwrap();

        let result = open_partial(&destination);
        let error = result.err().map(|error| error.to_string());
        let contents = std::fs::read(&outside).unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        assert!(error.is_some(), "a partial-file symlink must be rejected: {error:?}");
        assert_eq!(contents, b"keep", "the link target must not be opened for writing");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn partial_download_rejects_a_hard_link() {
        let root = std::env::temp_dir().join(format!("prestarter-test-partial-hard-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let outside = root.join("outside");
        let destination = root.join("java.part");
        std::fs::write(&outside, b"keep").unwrap();
        std::fs::hard_link(&outside, &destination).unwrap();

        let result = open_partial(&destination);
        let rejected = result.is_err();
        drop(result);
        let contents = std::fs::read(&outside).unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        assert!(rejected, "a hard-linked partial file must not be written in place");
        assert_eq!(contents, b"keep", "the other directory entry must remain unchanged");
    }

    #[test]
    fn fresh_download_starts_over_instead_of_resuming_a_retry() {
        use std::{
            io::{Read as _, Write as _},
            net::TcpListener,
            sync::{Arc, Mutex},
            thread,
        };

        let body = b"0123456789".to_vec();
        let expected = body.clone();
        let manifest = Manifest {
            version: "27.0.1.1".into(),
            filename: "jre.tar.gz".into(),
            size: body.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&body)),
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_requests = requests.clone();
        let server = thread::spawn(move || {
            for first in [true, false] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                let count = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..count]).to_ascii_lowercase();
                server_requests.lock().unwrap().push(request);
                let part = if first { &body[..body.len() / 2] } else { &body[..] };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    part.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(part).unwrap();
            }
        });

        let root = std::env::temp_dir().join(format!("prestarter-test-fresh-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dest = root.join("java.part");
        let result = real_download_file(&[url.as_str()], &manifest, &dest, false, &mut |_, _| {});
        server.join().unwrap();
        result.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), expected);
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "the interrupted attempt must be retried: {requests:?}");
        assert!(!requests[1].contains("range:"), "a fresh download must not send a Range header: {}", requests[1]);
        drop(requests);
        std::fs::remove_dir_all(root).unwrap();
    }
}
