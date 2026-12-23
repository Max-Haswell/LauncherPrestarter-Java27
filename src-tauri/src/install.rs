use crate::{
    config::JAVA_FEATURE_VERSION,
    download::{download_file, Manifest},
    runner::java_executable_file,
};
use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};
use tar::Archive;
use zip::read::ZipArchive;

const CURRENT_FILE: &str = "prestarter-java27.json";
const TEMP_PREFIX: &str = "prestarter-tmp-";

pub type Progress<'a> = dyn FnMut(u64, u64) + 'a;

pub struct Installed {
    pub manifest: Manifest,
    pub java_home: PathBuf,
}

fn install_dir_name(manifest: &Manifest) -> String {
    let hash = manifest.sha256.to_ascii_lowercase();
    format!("JRE-{JAVA_FEATURE_VERSION}-{}", &hash[..12])
}

/// macOS archives keep the Java home in `Contents/Home`.
fn find_java_home(dir: &Path) -> Option<PathBuf> {
    [dir.to_path_buf(), dir.join("Contents/Home")]
        .into_iter()
        .find(|home| java_executable_file(home).is_file())
}

/// The last successfully installed Java, if it is still usable.
pub fn installed(store: &Path) -> Option<Installed> {
    let json = fs::read_to_string(store.join(CURRENT_FILE)).ok()?;
    let manifest: Manifest = serde_json::from_str(&json).ok()?;
    manifest.validate().ok()?;
    let java_home = find_java_home(&store.join(install_dir_name(&manifest)))?;
    Some(Installed { manifest, java_home })
}

/// Forget the current installation so that it gets downloaded again.
pub fn invalidate(store: &Path) {
    let _ = fs::remove_file(store.join(CURRENT_FILE));
}

/// Download, verify and unpack Java. The previous installation is only replaced on success.
pub fn install(
    store: &Path,
    base_url: &str,
    manifest: &Manifest,
    on_download: &mut Progress,
    on_extract: &mut Progress,
) -> Result<Installed> {
    fs::create_dir_all(store)?;
    let previous = installed(store).map(|i| install_dir_name(&i.manifest));
    let temp = store.join(format!("{TEMP_PREFIX}{}", std::process::id()));
    remove_if_exists(&temp)?;
    fs::create_dir_all(&temp)?;

    let result = install_from(store, &temp, base_url, manifest, on_download, on_extract);
    let _ = fs::remove_dir_all(&temp);
    let installed = result?;

    cleanup(store, &install_dir_name(manifest), previous.as_deref());
    Ok(installed)
}

fn install_from(
    store: &Path,
    temp: &Path,
    base_url: &str,
    manifest: &Manifest,
    on_download: &mut Progress,
    on_extract: &mut Progress,
) -> Result<Installed> {
    let archive = temp.join(&manifest.filename);
    download_file(base_url, manifest, &archive, on_download)?;

    let unpacked = temp.join("unpacked");
    fs::create_dir(&unpacked)?;
    if manifest.filename.ends_with(".zip") {
        extract_zip(&archive, &unpacked, on_extract)?;
    } else {
        extract_tar_gz(&archive, &unpacked, on_extract)?;
    }

    let root = single_child_dir(&unpacked)?.unwrap_or(unpacked);
    if find_java_home(&root).is_none() {
        bail!("The downloaded archive does not contain a Java executable");
    }

    let target = store.join(install_dir_name(manifest));
    if target.exists() {
        // A damaged copy of the same build: move it out of the way.
        fs::rename(&target, temp.join("replaced"))
            .context("Cannot replace the old Java. Close the launcher and the game, then retry")?;
    }
    fs::rename(&root, &target)?;

    // Written last and atomically: only a complete installation is ever recorded.
    let pending = temp.join(CURRENT_FILE);
    fs::write(&pending, serde_json::to_string_pretty(manifest)?)?;
    fs::rename(pending, store.join(CURRENT_FILE))?;

    installed(store).ok_or_else(|| anyhow!("Java installation failed"))
}

fn remove_if_exists(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn single_child_dir(dir: &Path) -> io::Result<Option<PathBuf>> {
    let mut entries = fs::read_dir(dir)?;
    let (Some(first), None) = (entries.next(), entries.next()) else {
        return Ok(None);
    };
    let path = first?.path();
    Ok(path.is_dir().then_some(path))
}

/// Best-effort removal of old builds and leftovers of interrupted installations.
fn cleanup(store: &Path, current: &str, previous: Option<&str>) {
    let Ok(entries) = fs::read_dir(store) else { return };
    let prefix = format!("JRE-{JAVA_FEATURE_VERSION}-");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name != current && Some(name.as_str()) != previous {
            // Renaming first fails on Windows while the Java is in use, so it stays intact.
            let trash = store.join(format!("{TEMP_PREFIX}old-{name}"));
            if fs::rename(entry.path(), &trash).is_ok() {
                let _ = fs::remove_dir_all(trash);
            }
        } else if name.starts_with(TEMP_PREFIX) {
            let age = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
            // Recent folders may belong to another running prestarter.
            if age.is_some_and(|age| age > Duration::from_secs(24 * 60 * 60)) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

fn extract_zip(archive: &Path, dest: &Path, progress: &mut Progress) -> Result<()> {
    let mut zip = ZipArchive::new(File::open(archive)?)?;
    let total = zip.len() as u64;

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let relative = entry
            .enclosed_name()
            .ok_or_else(|| anyhow!("Unsafe path in archive: {}", entry.name()))?;
        let path = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(path)?;
        } else {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            io::copy(&mut entry, &mut File::create(path)?)?;
        }
        progress(i as u64 + 1, total);
    }
    Ok(())
}

fn extract_tar_gz(archive: &Path, dest: &Path, progress: &mut Progress) -> Result<()> {
    let file = File::open(archive)?;
    let total = file.metadata()?.len();
    let reader = ProgressReader { inner: file, total, processed: 0, progress };
    let mut tar = Archive::new(GzDecoder::new(reader));

    for entry in tar.entries()? {
        let mut entry = entry?;
        // `unpack_in` refuses to write outside of `dest`.
        if !entry.unpack_in(dest)? {
            bail!("Unsafe path in archive: {}", entry.path()?.display());
        }
    }
    Ok(())
}

struct ProgressReader<'a, 'b, R: Read> {
    inner: R,
    total: u64,
    processed: u64,
    progress: &'a mut Progress<'b>,
}

impl<R: Read> Read for ProgressReader<'_, '_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.processed += n as u64;
        (self.progress)(self.processed, self.total);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use sha2::{Digest, Sha256};
    use std::{io::Write, net::TcpListener, thread};

    fn temp_store(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("prestarter-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn java_path() -> &'static str {
        if cfg!(windows) { "jre/bin/javaw.exe" } else { "jre/bin/java" }
    }

    fn tar_gz(path: &str) -> Vec<u8> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o755);
        // Written directly to allow unsafe paths, which `append_data` rejects.
        header.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
        header.set_cksum();
        builder.append(&header, &b"java"[..]).unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    /// Serve the body once and return the base URL.
    fn serve(body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        });
        url
    }

    fn manifest(body: &[u8]) -> Manifest {
        Manifest {
            version: "27.0.1+1".into(),
            filename: "jre.tar.gz".into(),
            size: body.len() as u64,
            sha256: format!("{:x}", Sha256::digest(body)),
        }
    }

    fn run(store: &Path, body: Vec<u8>, manifest: &Manifest) -> Result<Installed> {
        install(store, &serve(body), manifest, &mut |_, _| {}, &mut |_, _| {})
    }

    #[test]
    fn installs_and_keeps_previous_java_when_update_fails() {
        let store = temp_store("update");
        let body = tar_gz(java_path());
        let first = manifest(&body);
        run(&store, body.clone(), &first).unwrap();

        let mut broken = manifest(&body);
        broken.sha256 = "0".repeat(64);
        assert!(run(&store, body, &broken).is_err());

        assert_eq!(installed(&store).unwrap().manifest.sha256, first.sha256);
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn rejects_path_traversal() {
        let store = temp_store("traversal");
        let body = tar_gz("../escaped");
        let manifest = manifest(&body);
        assert!(run(&store, body, &manifest).is_err());
        assert!(!store.join("escaped").exists());
        assert!(installed(&store).is_none());
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn rejects_other_java_versions_and_paths() {
        let mut m = manifest(b"x");
        m.version = "25.0.1".into();
        assert!(m.validate().is_err());
        m.version = "27".into();
        m.filename = "../jre.zip".into();
        assert!(m.validate().is_err());
    }
}
