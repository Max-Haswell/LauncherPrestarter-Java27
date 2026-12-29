use crate::{
    config::java_dir_suffix,
    download::{download_file, Manifest},
    runner::{has_java_bin, java_home_in, java_root},
    system::{check_free_space, free_space},
};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use flate2::read::GzDecoder;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use tar::Archive;
use zip::read::ZipArchive;

pub const CURRENT_FILE: &str = crate::runner::OUR_JAVA_FILE;
/// Windows does not remove folders of an older version while its `javaw.exe` is still running.
const REPLACED_PREFIX: &str = "prestarter-replaced-";
/// Written into a Java folder while it is being put in place, removed when it is complete.
const UNFINISHED_FILE: &str = "prestarter-unfinished";
const TEMP_PREFIX: &str = "prestarter-tmp-";
/// Marked so that the window can tell them to the player.
const BUSY_REPLACE: &str = "Cannot replace the old Java. Close the launcher and the game, then retry";
const BUSY_MOVE: &str = "Cannot move Java into place. Close the launcher and the game, then retry";
/// Kept between runs so that an interrupted download can be continued.
const PARTIAL_PREFIX: &str = "prestarter-download-";

pub type Progress<'a> = dyn FnMut(u64, u64) + 'a;

#[derive(Clone)]
pub(crate) struct PreviousInstallation {
    manifest: Manifest,
    manifest_json: Option<Vec<u8>>,
    original_root: PathBuf,
    saved_root: PathBuf,
}

pub struct Installed {
    pub manifest: Manifest,
    pub java_home: PathBuf,
    pub(crate) previous: Option<PreviousInstallation>,
}

impl Installed {
    /// Whether this installation has a predecessor that must survive until the new Java starts.
    pub fn has_previous(&self) -> bool {
        self.previous.is_some()
    }

    /// Forget the predecessor after the replacement has started successfully.
    pub fn commit_previous(&mut self) {
        if let Some(previous) = self.previous.take() {
            // Never remove the runtime that was just started, including a macOS layout change.
            if previous.saved_root.as_path() != java_root(&self.java_home) {
                let _ = fs::remove_dir_all(previous.saved_root);
            }
        }
    }

    /// Remove the failed replacement and restore the predecessor and its ownership record.
    /// The returned value is the restored runtime, suitable for a read-only fallback launch.
    /// An error means that the caller must not assume that either the old runtime or its
    /// manifest was restored; the transaction below makes a best effort to put both back.
    pub fn rollback_previous(&mut self, store: &Path) -> Result<Installed> {
        let previous = self
            .previous
            .clone()
            .ok_or_else(|| anyhow!("There is no previous Java to restore"))?;
        let restored = rollback_previous_impl(store, &self.java_home, &previous, &mut |path, data| -> Result<()> {
            crate::safe_fs::write(path, data)?;
            Ok(())
        })?;
        self.previous = None;
        Ok(restored)
    }
}

/// Restore a predecessor without deleting the new runtime until the old manifest is safely in
/// place. The writer is injectable so a regression test can fail the manifest write after the
/// directory moves and verify the complete recovery, rather than only testing a happy path.
fn rollback_previous_impl(
    store: &Path,
    java_home: &Path,
    previous: &PreviousInstallation,
    write_manifest: &mut dyn FnMut(&Path, &[u8]) -> Result<()>,
) -> Result<Installed> {
    let manifest_path = store.join(CURRENT_FILE);
    let current_manifest = crate::safe_fs::read(&manifest_path)
        .with_context(|| format!("Cannot read current Java manifest {}", manifest_path.display()))?;
    let remembered = remembered(store)
        .ok_or_else(|| anyhow!("The current Java manifest does not identify the new runtime"))?;
    let new_root = java_root(java_home).to_path_buf();
    if remembered.java_home != new_root {
        bail!("The current Java manifest does not own {}", new_root.display());
    }

    let old_root = previous.original_root.clone();
    let saved_root = previous.saved_root.clone();
    let old_manifest = match &previous.manifest_json {
        Some(json) => json.clone(),
        None => serde_json::to_vec(&previous.manifest)?,
    };
    let new_root_present = match fs::symlink_metadata(&new_root) {
        Ok(metadata) => {
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                bail!("The new Java path is not a regular directory: {}", new_root.display());
            }
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot inspect {}", new_root.display()));
        }
    };

    // Keep the failed runtime recoverable until the old state is committed. A locked Windows
    // directory makes this rename fail before anything else is changed, which is safe.
    let holding = if new_root_present { Some(create_temp_dir(store)?) } else { None };
    let backup = holding.as_ref().map(|directory| directory.join("new-runtime"));
    if let (Some(holding), Some(backup)) = (holding.as_ref(), backup.as_ref()) {
        if let Err(error) = fs::rename(&new_root, backup) {
            let _ = fs::remove_dir(holding);
            return Err(error).with_context(|| format!("Cannot preserve the new Java in {}", backup.display()));
        }
    }

    let mut old_moved = false;
    let result = (|| -> Result<Installed> {
        if saved_root != old_root {
            if !path_is_absent(&old_root) {
                bail!("Cannot restore the previous Java over {}", old_root.display());
            }
            fs::rename(&saved_root, &old_root)
                .with_context(|| format!("Cannot restore the previous Java in {}", old_root.display()))?;
            old_moved = true;
        }
        let restored_home = java_home_in(&old_root)
            .ok_or_else(|| anyhow!("The restored Java in {} is not usable", old_root.display()))?;
        write_manifest(&manifest_path, &old_manifest)?;
        Ok(Installed {
            manifest: previous.manifest.clone(),
            java_home: restored_home,
            previous: None,
        })
    })();

    match result {
        Ok(installed) => {
            // The old state is now consistent. A failed cleanup must not turn a successful
            // rollback into an error; the preserved failed runtime is never followed as a link.
            if let Some(backup) = backup.as_ref() {
                let _ = fs::remove_dir_all(backup);
            }
            if let Some(holding) = holding.as_ref() {
                let _ = fs::remove_dir(holding);
            }
            Ok(installed)
        }
        Err(error) => {
            let mut recovery_errors = Vec::new();
            if old_moved {
                if let Err(recovery) = fs::rename(&old_root, &saved_root) {
                    recovery_errors.push(format!("cannot put the previous Java back: {recovery}"));
                }
            }
            if let Some(backup) = backup.as_ref() {
                if !path_is_absent(&new_root) {
                    recovery_errors.push(format!("the new Java path is still occupied: {}", new_root.display()));
                } else if let Err(recovery) = fs::rename(backup, &new_root) {
                    recovery_errors.push(format!("cannot put the new Java back: {recovery}"));
                }
            }
            // `safe_fs::write` is atomic in production. Restore the original bytes as well so
            // even an injected writer that wrote before returning an error cannot leave a new
            // manifest naming a runtime that has been moved away.
            if let Err(recovery) = crate::safe_fs::write(&manifest_path, &current_manifest) {
                recovery_errors.push(format!("cannot restore the current manifest: {recovery}"));
            }
            if let Some(holding) = holding.as_ref() {
                let _ = fs::remove_dir(holding);
            }
            if recovery_errors.is_empty() {
                Err(error)
            } else {
                Err(anyhow!("{error:#}; rollback recovery also failed: {}", recovery_errors.join("; ")))
            }
        }
    }
}

fn path_is_absent(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

/// Create a directory only when it is absent, and never accept a symlink in its place.
pub(crate) fn ensure_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(()),
        Ok(_) => bail!("Path is not a regular directory: {}", path.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path)
                .with_context(|| format!("Cannot create folder {}", path.display()))?;
            // create_dir_all may accept a directory that appeared while it was running.
            // Recheck the final entry instead of trusting the earlier NotFound result.
            let metadata = fs::symlink_metadata(path)
                .with_context(|| format!("Cannot inspect folder {}", path.display()))?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                bail!("Path is not a regular directory: {}", path.display());
            }
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("Cannot inspect folder {}", path.display())),
    }
}

/// `updates/jre-<version without build number>-<platform>` inside the store.
fn java_dir(store: &Path, manifest: &Manifest) -> PathBuf {
    // Build metadata does not identify a different installation directory. Use the same parser
    // as version comparison so a numeric `-5` and `+5` cannot select different runtimes.
    let version = crate::system::version_parts(&manifest.version).0;
    store.join("updates").join(format!("jre-{version}-{}", java_dir_suffix()))
}

/// The last successfully installed Java, if it is still usable.
pub fn installed(store: &Path) -> Option<Installed> {
    // The checks see their scenes and nothing else on this computer.
    #[cfg(test)]
    if !crate::config::may_touch(store) {
        return None;
    }
    // `java_home_in` deliberately permits internal links, but an intermediate store/updates
    // link would make the lexical installation path point at an external runtime.
    if !crate::safe_fs::is_regular_directory(store)
        || !crate::safe_fs::is_regular_directory(&store.join("updates"))
    {
        return None;
    }
    let json = crate::safe_fs::read(&store.join(CURRENT_FILE)).ok()?;
    let manifest: Manifest = serde_json::from_slice(&json).ok()?;
    manifest.validate().ok()?;
    let root = java_dir(store, &manifest);
    let java_home = java_home_in(&root)?;
    // An installation that was never finished is no installation. Check both locations so
    // interrupted installations made by older versions are still recognized on macOS.
    // A dangling symlink is still an entry left by an interrupted installation. `exists()`
    // would follow it and mistake that entry for an absent marker.
    if !path_is_absent(&java_home.join(UNFINISHED_FILE)) || !path_is_absent(&root.join(UNFINISHED_FILE)) {
        return None;
    }
    Some(Installed {
        manifest,
        java_home,
        previous: None,
    })
}

/// The last Java of this prestarter as its manifest remembers it, whether it is usable or not.
pub fn remembered(store: &Path) -> Option<Installed> {
    // The checks see their scenes and nothing else on this computer.
    #[cfg(test)]
    if !crate::config::may_touch(store) {
        return None;
    }
    // Keep remembering an owned path when `updates` is absent (cleanup of a stale manifest),
    // but never derive an ownership path through a link to another directory.
    let updates = store.join("updates");
    if !crate::safe_fs::is_regular_directory(store)
        || (!path_is_absent(&updates) && !crate::safe_fs::is_regular_directory(&updates))
    {
        return None;
    }
    let json = crate::safe_fs::read(&store.join(CURRENT_FILE)).ok()?;
    let manifest: Manifest = serde_json::from_slice(&json).ok()?;
    manifest.validate().ok()?;
    Some(Installed {
        java_home: java_dir(store, &manifest),
        manifest,
        previous: None,
    })
}

/// Download, verify and unpack Java. The previous installation is only replaced on success.
/// `allow_pending` false forgets an unfinished download instead of continuing it.
pub fn install(
    store: &Path,
    base_urls: &[&str],
    manifest: &Manifest,
    allow_pending: bool,
    on_download: &mut Progress,
    on_extract: &mut Progress,
) -> Result<Installed> {
    install_impl(
        store,
        base_urls,
        manifest,
        allow_pending,
        on_download,
        on_extract,
        false,
    )
}

/// Install for a launch, retaining the previous owned runtime until that launch succeeds.
/// The caller must commit or roll back the returned installation.
pub fn install_for_launch(
    store: &Path,
    base_urls: &[&str],
    manifest: &Manifest,
    allow_pending: bool,
    on_download: &mut Progress,
    on_extract: &mut Progress,
) -> Result<Installed> {
    install_impl(
        store,
        base_urls,
        manifest,
        allow_pending,
        on_download,
        on_extract,
        true,
    )
}

fn install_impl(
    store: &Path,
    base_urls: &[&str],
    manifest: &Manifest,
    allow_pending: bool,
    on_download: &mut Progress,
    on_extract: &mut Progress,
    preserve_previous: bool,
) -> Result<Installed> {
    // `fetch_manifest` validates network input already, but this function is also used by
    // publishing and tests directly. Never move files before rejecting an invalid manifest.
    manifest.validate()?;
    ensure_directory(store)?;
    // Remember the previous installation before the new manifest is written. A stray Java
    // folder without this manifest is not ours and must never be removed here.
    let previous = installed(store);
    let previous_manifest_json = previous
        .as_ref()
        .and_then(|_| crate::safe_fs::read(&store.join(CURRENT_FILE)).ok());
    // Keep the ownership record from before the new manifest is written. It is
    // needed to distinguish our replaced directory from an unrelated stale one.
    let owned_before = remembered(store);
    let archive = partial_file(store, manifest);
    if !allow_pending {
        // Never a file of this computer in the checks: only a folder of their own.
        #[cfg(test)]
        if !crate::config::may_touch(store) {
            return Err(anyhow!("Cannot use the folder {}", store.display()));
        }
        let _ = fs::remove_file(&archive);
    }
    // The archive and about three times as much for the unpacked files. A partial file can
    // pay for at most one archive: an oversized leftover must not reduce the extraction reserve.
    let downloaded = fs::symlink_metadata(&archive).map_or(0, |m| if m.is_file() { m.len() } else { 0 });
    let credit = downloaded.min(manifest.size);
    let needed = manifest.size.saturating_mul(4).saturating_sub(credit);
    check_free_space(free_space(store), needed)?;
    // A PID can be reused after a crash. Never recursively delete a pre-existing
    // directory with that name: it may contain a runtime or another user's files.
    let temp = create_temp_dir(store)?;

    let result = install_from(store, &temp, base_urls, manifest, allow_pending, on_download, on_extract);
    let _ = fs::remove_dir_all(&temp);
    match result {
        Ok(mut installed) => {
            let _ = fs::remove_file(&archive);
            // Other builds' `.part` files are resumable downloads and must survive.
            let replaced = store.join(format!("{REPLACED_PREFIX}{}", std::process::id()));
            let target = java_dir(store, manifest);
            if preserve_previous {
                // Keep both possible locations of the predecessor: a different version stays
                // in updates, while a same-name replacement is in `prestarter-replaced-*`.
                installed.previous = previous.as_ref().and_then(|old| {
                    let original_root = java_root(&old.java_home).to_path_buf();
                    let saved_root = if original_root == java_root(&installed.java_home) {
                        replaced.clone()
                    } else {
                        original_root.clone()
                    };
                    java_home_in(&saved_root)?;
                    let manifest_json = match previous_manifest_json.clone() {
                        Some(json) => Some(json),
                        None => serde_json::to_string_pretty(&old.manifest)
                            .ok()
                            .map(String::into_bytes),
                    };
                    Some(PreviousInstallation {
                        manifest: old.manifest.clone(),
                        manifest_json,
                        original_root,
                        saved_root,
                    })
                });
                // With no usable predecessor there is nothing to roll back to. Retain the
                // old cleanup for an owned, damaged same-name directory without keeping a
                // Java layout in a permanent replacement folder.
                if previous.is_none()
                    && owned_before
                        .as_ref()
                        .is_some_and(|old| old.java_home.as_path() == target.as_path())
                {
                    let _ = fs::remove_dir_all(&replaced);
                }
            } else {
                // Remove a replacement directory only when the pre-install manifest proves
                // that this Prestarter owned the runtime moved into it.
                if owned_before
                    .as_ref()
                    .is_some_and(|old| old.java_home.as_path() == target.as_path())
                {
                    let _ = fs::remove_dir_all(&replaced);
                }
                // A newer build replaces only Java that this prestarter installed itself. If the
                // old folder is still in use, removal fails and it is left for the next cleanup.
                if let Some(previous) = previous {
                    // Compare installation roots, not just `Contents/Home`: changing layouts must
                    // never cause the newly installed runtime to be removed as its predecessor.
                    if java_root(&previous.java_home) != java_root(&installed.java_home) {
                        let _ = fs::remove_dir_all(java_root(&previous.java_home));
                    }
                }
            }
            Ok(installed)
        }
        Err(error) => {
            // A fresh download is not resumable: do not leave an empty or damaged `.part`
            // file behind when the server could not be reached.
            if !allow_pending {
                let _ = fs::remove_file(&archive);
            }
            Err(error)
        }
    }
}

fn install_from(
    store: &Path,
    temp: &Path,
    base_urls: &[&str],
    manifest: &Manifest,
    allow_pending: bool,
    on_download: &mut Progress,
    on_extract: &mut Progress,
) -> Result<Installed> {
    let archive = partial_file(store, manifest);
    download_file(base_urls, manifest, &archive, allow_pending, on_download)?;

    // Only an archive that is exactly the one of the manifest is ever unpacked or installed.
    // Verification and extraction share one descriptor: reopening the path here would allow a
    // replaced regular file to bypass the checksum that was just verified.
    let mut archive_file = crate::safe_fs::open_read(&archive)
        .with_context(|| format!("Cannot read {}", archive.display()))?;
    crate::download::verify_file_handle(&mut archive_file, manifest)?;
    archive_file.seek(SeekFrom::Start(0))?;

    let unpacked = temp.join("unpacked");
    fs::create_dir(&unpacked)?;
    if manifest.filename.ends_with(".zip") {
        extract_zip_from(&mut archive_file, &unpacked, on_extract)?;
    } else {
        extract_tar_gz_from(&mut archive_file, &unpacked, on_extract)?;
    }

    let Some(root) = java_archive_root(&unpacked)? else {
        bail!("The downloaded archive does not contain a Java executable");
    };
    let root_java_home = java_home_in(&root)
        .ok_or_else(|| anyhow!("The downloaded archive does not contain a Java executable"))?;

    #[cfg(test)]
    if !crate::config::may_touch(store) {
        return Err(anyhow!("Cannot use the folder {}", store.display()));
    }

    let target = java_dir(store, manifest);
    // A directory with the right name is not automatically ours. In particular, a launcher
    // may have installed a runtime of the same version here without our manifest. Never move
    // or replace such a directory: the previous manifest is the ownership record we have.
    // `symlink_metadata` also treats a dangling link as present instead of mistaking it for an
    // absent target and replacing it.
    let owned_target = remembered(store).is_some_and(|old| old.java_home == target);
    if !path_is_absent(&target) {
        let metadata = fs::symlink_metadata(&target)
            .with_context(|| format!("Cannot inspect Java target {}", target.display()))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            bail!("Java target is not a regular directory: {}", target.display());
        }
        if !owned_target {
            return Err(anyhow!(
                "Cannot replace Java in {}: it was not installed by this prestarter",
                target.display()
            ));
        }
    }
    // The marker belongs to the actual Java home. In a macOS archive that is Contents/Home,
    // not the archive root; otherwise `installed` would never see an interrupted installation.
    crate::safe_fs::write(&root_java_home.join(UNFINISHED_FILE), b"")?;
    let updates = store.join("updates");
    ensure_directory(&updates)?;
    let replaced = store.join(format!("{REPLACED_PREFIX}{}", std::process::id()));
    if !path_is_absent(&replaced) {
        let metadata = fs::symlink_metadata(&replaced)
            .with_context(|| format!("Cannot inspect replacement folder {}", replaced.display()))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            bail!("Replacement path is not a regular directory: {}", replaced.display());
        }
        // A stale replacement may contain a runtime moved by an older version. Only an empty
        // temporary directory is safe to discard; never delete a Java layout or unknown files.
        if has_java_bin(&replaced) || !directory_has_no_files(&replaced) {
            return Err(anyhow!("Cannot use the replacement folder {}; it contains files or Java", replaced.display()));
        }
        remove_if_exists(&replaced)?;
    }
    // Serialize before moving either directory. No error can then escape the post-rename
    // transaction and bypass its rollback.
    let pending_manifest = serde_json::to_string_pretty(manifest)?;
    let manifest_path = store.join(CURRENT_FILE);
    let pending = temp.join(CURRENT_FILE);
    if !path_is_absent(&target) {
        // A folder cannot be renamed while a game is running from it. Leaving it untouched is
        // safer than trying to install over it or deleting a runtime that another process uses.
        fs::rename(&target, &replaced).context(BUSY_REPLACE)?;
    }
    if let Err(e) = fs::rename(&root, &target) {
        let restored = if path_is_absent(&replaced) {
            Ok(())
        } else {
            fs::rename(&replaced, &target)
        };
        return match restored {
            Ok(()) => Err(e).context(BUSY_MOVE),
            Err(restore) => Err(e)
                .context(BUSY_MOVE)
                .context(format!("Could not restore the previous Java: {restore}")),
        };
    }

    // Everything that can fail after the directory rename belongs to this transaction. In
    // particular, marker removal and validation must not return early through `?` and leave
    // the new runtime at target while the old manifest still names the replaced runtime.
    let committed = (|| -> Result<Installed> {
        let java_home = java_home_in(&target).ok_or_else(|| anyhow!("Java installation failed"))?;
        let _ = fs::remove_file(java_home.join(UNFINISHED_FILE));
        if java_root(&java_home) != java_home.as_path() {
            let _ = fs::remove_file(target.join(UNFINISHED_FILE));
        }
        if !path_is_absent(&java_home.join(UNFINISHED_FILE))
            || (java_root(&java_home) != java_home.as_path() && !path_is_absent(&target.join(UNFINISHED_FILE)))
        {
            bail!("Java installation failed: the unfinished marker could not be removed");
        }

        crate::safe_fs::write(&pending, pending_manifest.as_bytes())?;
        fs::rename(&pending, &manifest_path)?;
        Ok(Installed {
            manifest: manifest.clone(),
            java_home,
            previous: None,
        })
    })();

    match committed {
        Ok(installed) => Ok(installed),
        Err(error) => {
            // The old manifest was not replaced. Restore only directories and report a failed
            // restore instead of silently leaving the old manifest naming the new runtime.
            let new_removed = fs::remove_dir_all(&target).is_ok() || path_is_absent(&target);
            let old_restored = if !path_is_absent(&replaced) {
                new_removed
                    && (fs::rename(&replaced, &target).is_ok() || path_is_absent(&replaced))
            } else {
                new_removed
            };
            if !old_restored {
                return Err(error)
                    .context(BUSY_MOVE)
                    .context("Could not restore the previous Java directory");
            }
            Err(error).context(BUSY_MOVE)
        }
    }
}

/// Named after the checksum: another Java build never continues this file.
fn partial_file(store: &Path, manifest: &Manifest) -> PathBuf {
    store.join(format!("{PARTIAL_PREFIX}{}.part", manifest.sha256.to_ascii_lowercase()))
}

/// Whether a Java folder in use may stay: only a Java of another version that this prestarter
/// installed itself. Java of a launcher installed on this computer is not ours to move.
pub fn may_stay_in_use(store: &Path, target: &Path) -> bool {
    let updates = store.join("updates");
    if !crate::safe_fs::is_regular_directory(store)
        || !crate::safe_fs::is_regular_directory(&updates)
    {
        return false;
    }
    let Ok(entries) = fs::read_dir(updates) else {
        return false;
    };
    let ours = crate::safe_fs::read(&store.join(CURRENT_FILE))
        .ok()
        .and_then(|json| serde_json::from_slice::<Manifest>(&json).ok());
    let ours = ours.is_some_and(|manifest| java_dir(store, &manifest) != target);
    ours && entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        crate::runner::is_java27_name(&name) && entry.path().is_dir()
    })
}

fn create_temp_dir(store: &Path) -> io::Result<PathBuf> {
    let pid = std::process::id();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for sequence in 0..1000u32 {
        let path = store.join(format!("{TEMP_PREFIX}{pid}-{nonce}-{sequence}"));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Cannot allocate a unique temporary installation folder",
    ))
}

fn remove_if_exists(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Whether a directory tree contains no files or links. Empty directories are safe
/// to remove; an unreadable entry is treated as content and preserved.
fn directory_has_no_files(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let Ok(kind) = entry.file_type() else {
            return false;
        };
        if kind.is_dir() {
            if !directory_has_no_files(&entry.path()) {
                return false;
            }
        } else {
            return false;
        }
    }
    true
}

/// Find the installation root without rejecting harmless archive metadata such as
/// `__MACOSX`. If more than one Java installation is present, refuse to guess.
fn java_archive_root(dir: &Path) -> io::Result<Option<PathBuf>> {
    let mut pending = vec![dir.to_path_buf()];
    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();
    while let Some(directory) = pending.pop() {
        if let Some(home) = java_home_in(&directory) {
            // A macOS runtime is found both at its archive root and at Contents/Home. Count
            // that runtime once, while still looking for a different nested runtime.
            let root = crate::runner::java_root(&home).to_path_buf();
            if seen.insert(root.clone()) {
                candidates.push(root);
            }
        }
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            // Do not follow archive symlinks while discovering runtimes. Extraction has already
            // validated their targets; following them here could inspect files outside dest.
            if entry.file_type()?.is_dir() && entry.file_name() != std::ffi::OsStr::new("__MACOSX") {
                pending.push(entry.path());
            }
        }
    }
    match candidates.len() {
        0 => Ok(None),
        1 => Ok(candidates.pop()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Archive contains multiple Java installations",
        )),
    }
}

/// Unpacking folders left by a closed or crashed prestarter. Only one prestarter
/// runs at a time, so none of them is in use. Java folders are never touched.
/// A replacement folder can contain a runtime moved by an older version; without a reliable
/// ownership record its `bin` directory is preserved rather than guessed to be ours.
pub fn remove_temp_folders(store: &Path) {
    #[cfg(test)]
    if !crate::config::may_touch(store) {
        return;
    }
    if !fs::symlink_metadata(store).is_ok_and(|metadata| {
        metadata.is_dir() && !metadata.file_type().is_symlink()
    }) {
        return;
    }
    for entry in entries_starting_with(store, TEMP_PREFIX) {
        // read_dir on a symlink follows its target. Only a real directory is eligible for
        // recursive cleanup; a link itself is unknown content and must be left alone.
        if !crate::safe_fs::is_regular_directory(&entry) {
            continue;
        }
        if !has_java_bin(&entry) && directory_has_no_files(&entry) {
            let _ = fs::remove_dir_all(entry);
        }
    }
    for entry in entries_starting_with(store, REPLACED_PREFIX) {
        if !crate::safe_fs::is_regular_directory(&entry) {
            continue;
        }
        if !has_java_bin(&entry) && directory_has_no_files(&entry) {
            let _ = fs::remove_dir_all(entry);
        }
    }
}

fn entries_starting_with<'a>(store: &Path, prefix: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    fs::read_dir(store)
        .into_iter()
        .flatten()
        .flatten()
        .filter(move |entry| entry.file_name().to_string_lossy().starts_with(prefix))
        .map(|entry| entry.path())
}

fn extract_zip(archive: &Path, dest: &Path, progress: &mut Progress) -> Result<()> {
    let mut file = crate::safe_fs::open_read(archive)?;
    extract_zip_from(&mut file, dest, progress)
}

fn zip_entry_read_limit(expected: u64) -> Result<u64> {
    expected
        .checked_add(1)
        .ok_or_else(|| anyhow!("ZIP entry is too large to verify its uncompressed size"))
}

fn extract_zip_from(archive: &mut File, dest: &Path, progress: &mut Progress) -> Result<()> {
    let mut zip = ZipArchive::new(archive)?;
    let total = zip.len() as u64;

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let relative = entry
            .enclosed_name()
            .ok_or_else(|| anyhow!("Unsafe path in archive: {}", entry.name()))?;
        let path = dest.join(relative);
        #[cfg(unix)]
        let unix_mode = entry.unix_mode();
        if entry.is_dir() {
            fs::create_dir_all(path)?;
        } else {
            let expected = entry.size();
            let read_limit = zip_entry_read_limit(expected)?;
            // A compressed archive can expand far beyond its own size. Check the actual
            // free space before every file instead of relying only on the pre-install estimate.
            check_free_space(free_space(dest), expected)
                .with_context(|| format!("Cannot unpack {}", path.display()))?;
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut output = File::create(&path)?;
            // Also enforce the central-directory size while decompressing. A malformed ZIP
            // must not write an unbounded stream merely because its declared size is small.
            let copied = {
                let mut limited = (&mut entry).take(read_limit);
                io::copy(&mut limited, &mut output)?
            };
            if copied != expected {
                bail!("Cannot unpack {}: the entry size does not match its metadata", path.display());
            }
            #[cfg(unix)]
            if let Some(mode) = unix_mode {
                use std::os::unix::fs::PermissionsExt;
                // ZIP stores the complete mode, including file type and setuid/setgid bits.
                // Java does not need privileged permission bits; never apply them to a downloaded file.
                fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o777))?;
            }
        }
        progress(i as u64 + 1, total);
    }
    Ok(())
}

fn link_target_escapes(dest: &Path, link: &Path, target: &Path) -> bool {
    if target.is_absolute() || target.has_root() {
        return true;
    }
    let Ok(relative) = link.strip_prefix(dest) else {
        return true;
    };
    let mut depth = 0usize;
    let parent = relative.parent().unwrap_or(Path::new(""));
    for component in parent.components().chain(target.components()) {
        match component {
            std::path::Component::Normal(_) => depth += 1,
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            std::path::Component::Prefix(_) | std::path::Component::RootDir => return true,
        }
    }
    false
}

/// `unpack_in` checks the parent of each entry, but a final symlink can itself point outside.
/// Check both its lexical target and its resolved target without following directory links while
/// walking the extracted tree. Safe internal links remain supported.
fn validate_archive_links(dest: &Path) -> Result<()> {
    fn visit(dest: &Path, root: &Path, directory: &Path) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                let target = fs::read_link(&path)?;
                if link_target_escapes(dest, &path, &target) {
                    bail!("Unsafe symbolic link in archive: {}", path.display());
                }
                match fs::canonicalize(&path) {
                    Ok(resolved) if !resolved.starts_with(root) => {
                        bail!("Symbolic link escapes the archive destination: {}", path.display());
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).with_context(|| format!("Cannot resolve {}", path.display())),
                }
            } else if kind.is_dir() {
                visit(dest, root, &path)?;
            }
        }
        Ok(())
    }

    let root = dest.canonicalize()?;
    visit(dest, root.as_path(), dest)
}

fn extract_tar_gz(archive: &Path, dest: &Path, progress: &mut Progress) -> Result<()> {
    let mut file = crate::safe_fs::open_read(archive)?;
    extract_tar_gz_from(&mut file, dest, progress)
}

fn extract_tar_gz_from(archive: &mut File, dest: &Path, progress: &mut Progress) -> Result<()> {
    let total = archive.metadata()?.len();
    let reader = ProgressReader { inner: archive, total, processed: 0, progress };
    let mut tar = Archive::new(GzDecoder::new(reader));

    for entry in tar.entries()? {
        let mut entry = entry?;
        // Check the uncompressed size immediately before writing this entry. The free-space
        // value decreases as earlier entries are unpacked, so a zip/tar bomb cannot consume
        // the whole disk after the initial archive-size estimate.
        if entry.size() > 0 {
            check_free_space(free_space(dest), entry.size())?;
        }
        // `unpack_in` refuses to write outside of `dest`.
        if !entry.unpack_in(dest)? {
            bail!("Unsafe path in archive: {}", entry.path()?.display());
        }
    }
    validate_archive_links(dest)?;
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

    fn temp_store(name: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        // These tests talk to a real server on this computer and see no launcher.
        let alone = crate::config::pretend_no_launcher_beside_real_server();
        let dir = std::env::temp_dir().join(format!("prestarter-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        crate::config::pretend_folder_of_its_own(&dir);
        (dir, alone)
    }

    fn java_path() -> String {
        format!("jre/bin/{}", if cfg!(windows) { "javaw.exe" } else { "java" })
    }

    fn zip_with_java() -> Vec<u8> {
        let mut bytes = io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut bytes);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file("jre/bin/java", options).unwrap();
            writer.write_all(b"java").unwrap();
            writer.finish().unwrap();
        }
        bytes.into_inner()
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

    #[cfg(unix)]
    fn tar_gz_with_link(link_path: &str, target: &str, file_path: &str) -> Vec<u8> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        link.set_mode(0o777);
        link.set_path(link_path).unwrap();
        link.set_link_name(target).unwrap();
        link.set_cksum();
        builder.append(&link, &b""[..]).unwrap();

        let mut file = tar::Header::new_gnu();
        file.set_size(4);
        file.set_mode(0o644);
        file.set_cksum();
        builder.append_data(&mut file, file_path, &b"java"[..]).unwrap();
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
        install(store, &[&serve(body)], manifest, true, &mut |_, _| {}, &mut |_, _| {})
    }

    #[test]
    fn installs_and_keeps_previous_java_when_update_fails() {
        let (store, _alone) = temp_store("update");
        let body = tar_gz(&java_path());
        let first = manifest(&body);
        run(&store, body.clone(), &first).unwrap();

        let mut broken = manifest(&body);
        broken.sha256 = "0".repeat(64);
        assert!(run(&store, body, &broken).is_err());

        let kept = installed(&store).expect("the first Java is kept");
        assert_eq!(kept.manifest.sha256, first.sha256);
            let folder = format!("updates/jre-27.0.1-{}", java_dir_suffix());
        assert!(store.join(folder).join("bin").is_dir());
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn invalid_manifest_is_rejected_before_touching_the_previous_java() {
        let (store, _alone) = temp_store("invalid-manifest");
        let body = tar_gz(&java_path());
        let old = manifest(&body);
        run(&store, body.clone(), &old).unwrap();
        let previous_manifest = fs::read(store.join(CURRENT_FILE)).unwrap();

        let mut invalid = manifest(&body);
        invalid.version = "25.0.1".into();
        let error = install(
            &store,
            &["http://127.0.0.1:1"],
            &invalid,
            true,
            &mut |_, _| {},
            &mut |_, _| {},
        )
        .map(|_| ())
        .unwrap_err();
        let kept = installed(&store);
        let manifest_unchanged = fs::read(store.join(CURRENT_FILE)).unwrap() == previous_manifest;
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&store).unwrap();

        assert!(error.to_string().contains("Java 27"), "{error}");
        assert!(manifest_unchanged, "an invalid manifest must not replace the old one");
        assert_eq!(kept.expect("the previous Java must remain").manifest.version, old.version);
    }

    #[test]
    fn failed_manifest_write_rolls_back_the_new_runtime() {
        let (store, _alone) = temp_store("manifest-write-rollback");
        let body = tar_gz(&java_path());
        let mut old = manifest(&body);
        old.version = "27.0.0.1".into();
        run(&store, body.clone(), &old).unwrap();
        let mut new = manifest(&body);
        new.version = "27.0.1.1".into();
        let new_target = java_dir(&store, &new);

        // The extraction callback can create a directory at the pending manifest path.
        // The real manifest write then fails after the new runtime has been moved into place.
        let result = install(
            &store,
            &[&serve(body)],
            &new,
            true,
            &mut |_, _| {},
            &mut |_, _| {
                for entry in fs::read_dir(&store).unwrap().flatten() {
                    if entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
                        let pending = entry.path().join(CURRENT_FILE);
                        if !pending.exists() {
                            fs::create_dir(&pending).unwrap();
                        }
                    }
                }
            },
        );
        let kept = installed(&store);
        let new_runtime_left = new_target.exists();
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&store).unwrap();

        assert!(result.is_err(), "the pending manifest write must fail");
        assert!(!new_runtime_left, "the unfinished new runtime must be rolled back");
        assert_eq!(kept.expect("the previous installation must remain").manifest.version, old.version);
    }

    #[test]
    fn failed_rollback_manifest_write_restores_both_runtimes() {
        let (store, _alone) = temp_store("rollback-manifest-write");
        let old_body = tar_gz(&java_path());
        let mut old = manifest(&old_body);
        old.version = "27.0.0.1".into();
        run(&store, old_body, &old).unwrap();

        let new_body = tar_gz(&java_path());
        let mut new = manifest(&new_body);
        new.version = "27.0.1.1".into();
        let installed = install_for_launch(
            &store,
            &[&serve(new_body)],
            &new,
            true,
            &mut |_, _| {},
            &mut |_, _| {},
        )
        .unwrap();
        let previous = installed.previous.clone().expect("the old runtime must be retained");
        let manifest_path = store.join(CURRENT_FILE);
        let before = fs::read(&manifest_path).unwrap();
        let new_root = java_dir(&store, &new);
        let old_root = java_dir(&store, &old);

        // Fail only the old-manifest write. Recovery uses the atomic filesystem writer and must
        // put the new runtime and its original manifest back, without deleting either runtime.
        let mut fail_old_manifest = |_path: &Path, _data: &[u8]| -> Result<()> {
            Err(anyhow!("injected manifest write failure"))
        };
        let result = rollback_previous_impl(
            &store,
            &installed.java_home,
            &previous,
            &mut fail_old_manifest,
        );
        let error = match result {
            Ok(_) => panic!("the injected manifest failure must be reported"),
            Err(error) => error,
        };
        let manifest_after = fs::read(&manifest_path).unwrap();
        let new_runtime = new_root.join("bin").join(if cfg!(windows) { "javaw.exe" } else { "java" });
        let old_runtime = old_root.join("bin").join(if cfg!(windows) { "javaw.exe" } else { "java" });
        let new_runtime_present = new_runtime.is_file();
        let old_runtime_present = old_runtime.is_file();
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&store).unwrap();

        assert!(error.to_string().contains("injected manifest write failure"), "{error}");
        assert_eq!(manifest_after, before, "the original manifest must survive a failed rollback");
        assert!(new_runtime_present, "the new runtime must be restored after recovery: {}", new_runtime.display());
        assert!(old_runtime_present, "the previous runtime must not be deleted: {}", old_runtime.display());
    }

    /// Drop the connection in the middle of the file, then serve the requested rest.
    fn serve_interrupted(body: Vec<u8>, ranges: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            let half = body.len() / 2;
            for first in [true, false] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                let n = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..n]).to_ascii_lowercase();
                let resume = !first && ranges && request.contains(&format!("range: bytes={half}-"));
                let head = if resume {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {half}-{}/{}\r\nContent-Length: {}",
                        body.len() - 1,
                        body.len(),
                        body.len() - half
                    )
                } else {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}", body.len())
                };
                let _ = write!(stream, "{head}\r\nConnection: close\r\n\r\n");
                let part = if first { &body[..half] } else if resume { &body[half..] } else { &body[..] };
                let _ = stream.write_all(part);
            }
        });
        url
    }

    #[test]
    fn continues_an_interrupted_download() {
        for (ranges, name) in [(true, "resume"), (false, "no-ranges")] {
            let (store, _alone) = temp_store(name);
            let body = tar_gz(&java_path());
            let manifest = manifest(&body);
            let url = serve_interrupted(body, ranges);
            install(&store, &[&url], &manifest, true, &mut |_, _| {}, &mut |_, _| {}).unwrap();
            assert!(!partial_file(&store, &manifest).exists());
            crate::config::pretend_folder_of_its_own_end();
            fs::remove_dir_all(store).unwrap();
        }
    }

    #[test]
    fn uses_a_mirror_when_the_main_server_is_down() {
        let (store, _alone) = temp_store("mirror");
        let body = tar_gz(&java_path());
        let manifest = manifest(&body);
        let mirror = serve(body);
        install(&store, &["http://127.0.0.1:1", &mirror.as_str()], &manifest, true, &mut |_, _| {}, &mut |_, _| {})
            .unwrap();
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_preserves_a_symlinked_temporary_folder() {
        let (store, _alone) = temp_store("temp-link");
        let outside = store.with_extension("outside");
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let link = store.join(format!("{TEMP_PREFIX}123"));
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        remove_temp_folders(&store);

        let link_preserved = fs::symlink_metadata(&link)
            .is_ok_and(|metadata| metadata.file_type().is_symlink());
        let outside_preserved = outside.is_dir();
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&store).unwrap();
        fs::remove_dir_all(&outside).unwrap();
        assert!(link_preserved, "cleanup must not remove an unknown symlink entry");
        assert!(outside_preserved, "cleanup must not follow a temporary-folder link");
    }

    #[test]
    fn removes_leftover_folders_only() {
        let (store, _alone) = temp_store("leftovers");
        fs::create_dir_all(store.join(format!("{TEMP_PREFIX}1/unpacked"))).unwrap();
        fs::create_dir_all(store.join("updates")).unwrap();
        remove_temp_folders(&store);
        assert!(!store.join(format!("{TEMP_PREFIX}1")).exists());
        assert!(store.join("updates").exists());
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn preserves_java_in_a_stale_replacement_folder() {
        let (store, _alone) = temp_store("stale-replacement");
        let replaced = store.join(format!("{REPLACED_PREFIX}99"));
        fs::create_dir_all(replaced.join("bin")).unwrap();
        fs::write(replaced.join("bin").join(if cfg!(windows) { "javaw.exe" } else { "java" }), b"java").unwrap();
        fs::create_dir_all(store.join(format!("{TEMP_PREFIX}99/unpacked"))).unwrap();

        remove_temp_folders(&store);
        assert!(replaced.join("bin").is_dir(), "an unowned Java layout is not guessed to be ours");
        assert!(!store.join(format!("{TEMP_PREFIX}99")).exists());
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn preserves_macos_java_in_a_stale_replacement_folder() {
        let (store, _alone) = temp_store("stale-replacement-macos");
        let replaced = store.join(format!("{REPLACED_PREFIX}99"));
        fs::create_dir_all(replaced.join("Contents").join("Home").join("bin")).unwrap();

        remove_temp_folders(&store);
        assert!(replaced.join("Contents").join("Home").join("bin").is_dir());
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn cleanup_preserves_java_and_unknown_files_in_temporary_folders() {
        let (store, _alone) = temp_store("cleanup-unknown");
        let temporary_java = store.join(format!("{TEMP_PREFIX}100"));
        fs::create_dir_all(temporary_java.join("Contents").join("Home").join("bin")).unwrap();
        let unknown = store.join(format!("{REPLACED_PREFIX}100"));
        fs::create_dir_all(&unknown).unwrap();
        fs::write(unknown.join("keep-me"), b"unknown").unwrap();
        let temporary_unknown = store.join(format!("{TEMP_PREFIX}101"));
        fs::create_dir_all(&temporary_unknown).unwrap();
        fs::write(temporary_unknown.join("keep-me"), b"unknown").unwrap();

        remove_temp_folders(&store);
        assert!(temporary_java.exists(), "a possible runtime in a temporary folder is preserved");
        assert_eq!(fs::read(unknown.join("keep-me")).unwrap(), b"unknown");
        assert_eq!(fs::read(temporary_unknown.join("keep-me")).unwrap(), b"unknown");
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn successful_install_preserves_other_partial_downloads() {
        let (store, _alone) = temp_store("other-partial");
        let body = tar_gz(&java_path());
        let current = manifest(&body);
        let mut other = current.clone();
        other.sha256 = "1".repeat(64);
        let other_partial = partial_file(&store, &other);
        fs::create_dir_all(&store).unwrap();
        fs::write(&other_partial, b"resume me").unwrap();

        run(&store, body, &current).unwrap();
        assert_eq!(fs::read(&other_partial).unwrap(), b"resume me");
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn install_does_not_delete_a_stale_pid_temporary_folder() {
        let (store, _alone) = temp_store("stale-temp-pid");
        let stale = store.join(format!("{TEMP_PREFIX}{}", std::process::id()));
        fs::create_dir_all(&stale).unwrap();
        fs::write(stale.join("keep-me"), b"unknown").unwrap();
        let body = tar_gz(&java_path());
        let offered = manifest(&body);

        run(&store, body, &offered).unwrap();
        assert_eq!(fs::read(stale.join("keep-me")).unwrap(), b"unknown");
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn tar_extraction_rejects_a_symlink_that_escapes_the_destination() {
        let root = std::env::temp_dir().join(format!("prestarter-test-tar-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let destination = root.join("unpacked");
        let outside = root.join("outside");
        fs::create_dir_all(&destination).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let archive = root.join("escape.tar.gz");
        fs::write(&archive, tar_gz_with_link("jre", "../outside", "jre/pwned")).unwrap();

        let result = extract_tar_gz(&archive, &destination, &mut |_, _| {});
        let escaped = outside.join("pwned").exists();
        let error = result.err().map(|error| error.to_string());
        fs::remove_dir_all(&root).unwrap();

        assert!(error.is_some(), "an escaping archive link must be rejected");
        assert!(!escaped, "an archive link must not write outside the extraction folder");
    }

    #[cfg(unix)]
    #[test]
    fn tar_extraction_rejects_a_final_symlink_to_an_external_executable() {
        let root = std::env::temp_dir().join(format!("prestarter-test-tar-final-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let destination = root.join("unpacked");
        fs::create_dir_all(&destination).unwrap();
        let outside = root.join("outside-java");
        fs::write(&outside, b"outside").unwrap();
        let archive = root.join("external-link.tar.gz");
        let target = outside.to_string_lossy().into_owned();
        fs::write(&archive, tar_gz_with_link("jre/bin/java", &target, "jre/release")).unwrap();

        let result = extract_tar_gz(&archive, &destination, &mut |_, _| {});
        let discovered = java_home_in(&destination.join("jre"));
        let contents = fs::read(&outside).unwrap();
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_err(), "an external final symlink must be rejected: {result:?}");
        assert!(discovered.is_none(), "the external executable must not be discovered");
        assert_eq!(contents, b"outside");
    }

    #[cfg(unix)]
    #[test]
    fn tar_extraction_keeps_a_safe_internal_symlink() {
        let root = std::env::temp_dir().join(format!("prestarter-test-tar-safe-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let destination = root.join("unpacked");
        fs::create_dir_all(&destination).unwrap();
        let archive = root.join("safe.tar.gz");
        fs::write(&archive, tar_gz_with_link("jre/link", "bin/java", "jre/bin/java")).unwrap();

        let result = extract_tar_gz(&archive, &destination, &mut |_, _| {});
        let linked_java = fs::read(destination.join("jre/link")).ok();
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_ok(), "a safe internal link must remain supported: {result:?}");
        assert_eq!(linked_java.as_deref(), Some(&b"java"[..]));
    }

    #[cfg(unix)]
    #[test]
    fn tar_extraction_rejects_a_symlinked_archive() {
        let root = std::env::temp_dir().join(format!("prestarter-test-tar-archive-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let destination = root.join("unpacked");
        fs::create_dir_all(&destination).unwrap();
        let real_archive = root.join("real.tar.gz");
        fs::write(&real_archive, tar_gz(&java_path())).unwrap();
        let archive = root.join("linked.tar.gz");
        std::os::unix::fs::symlink(&real_archive, &archive).unwrap();

        let result = extract_tar_gz(&archive, &destination, &mut |_, _| {});
        let extracted = destination.join("jre").exists();
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_err(), "a symlinked archive must not be opened for extraction: {result:?}");
        assert!(!extracted, "the rejected archive must not be unpacked");
    }

    #[test]
    fn tar_extraction_checks_free_space_for_uncompressed_entries() {
        let root = std::env::temp_dir().join(format!("prestarter-test-tar-space-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let destination = root.join("unpacked");
        fs::create_dir_all(&destination).unwrap();
        let archive = root.join("java.tar.gz");
        fs::write(&archive, tar_gz(&java_path())).unwrap();

        crate::system::pretend_free_space(Some(3));
        let result = extract_tar_gz(&archive, &destination, &mut |_, _| {});
        crate::system::pretend_free_space(None);
        let extracted = destination.join("jre/bin/java").exists();
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_err(), "a full disk must stop extraction: {result:?}");
        assert!(result.unwrap_err().to_string().contains("Not enough disk space"));
        assert!(!extracted, "the entry must not be written after the space check fails");
    }

    #[test]
    fn zip_entry_limit_rejects_overflow() {
        assert_eq!(zip_entry_read_limit(4).unwrap(), 5);
        assert!(zip_entry_read_limit(u64::MAX).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn zip_extraction_drops_special_permission_bits() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!("prestarter-test-zip-mode-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let destination = root.join("unpacked");
        fs::create_dir_all(&destination).unwrap();
        let mut body = zip_with_java();
        // Central directory external attributes are at offset 38 in each header. Replace the
        // ordinary mode with a regular file + setuid + 0755 mode, as a malicious ZIP could do.
        let central = body
            .windows(4)
            .position(|bytes| bytes == [0x50, 0x4b, 0x01, 0x02])
            .expect("the test ZIP has a central directory");
        body[central + 38..central + 42].copy_from_slice(&(0o104755u32 << 16).to_le_bytes());
        let archive = root.join("mode.zip");
        fs::write(&archive, body).unwrap();

        let result = extract_zip(&archive, &destination, &mut |_, _| {});
        let mode = fs::metadata(destination.join("jre/bin/java"))
            .map(|metadata| metadata.permissions().mode() & 0o7777)
            .ok();
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_ok(), "the ZIP must still be readable: {result:?}");
        assert_eq!(mode, Some(0o755), "setuid and other special bits must not be extracted");
    }

    #[test]
    fn zip_extraction_checks_free_space_for_uncompressed_entries() {
        let root = std::env::temp_dir().join(format!("prestarter-test-zip-space-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let destination = root.join("unpacked");
        fs::create_dir_all(&destination).unwrap();
        let archive = root.join("java.zip");
        fs::write(&archive, zip_with_java()).unwrap();

        crate::system::pretend_free_space(Some(3));
        let result = extract_zip(&archive, &destination, &mut |_, _| {});
        crate::system::pretend_free_space(None);
        let extracted = destination.join("jre/bin/java").exists();
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_err(), "a full disk must stop ZIP extraction: {result:?}");
        let error = result.unwrap_err();
        assert!(format!("{error:#}").contains("Not enough disk space"), "{error:#}");
        assert!(!extracted, "the ZIP entry must not be written after the space check fails");
    }

    #[cfg(unix)]
    #[test]
    fn extraction_uses_the_verified_archive_descriptor() {
        use std::io::Seek as _;

        let root = std::env::temp_dir().join(format!("prestarter-test-verified-archive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let body = zip_with_java();
        let archive = root.join("java.zip");
        fs::write(&archive, &body).unwrap();
        let manifest = manifest(&body);
        let mut file = crate::safe_fs::open_read(&archive).unwrap();
        crate::download::verify_file_handle(&mut file, &manifest).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();

        // Replacing the directory entry must not change the bytes of the verified descriptor.
        let replacement = root.join("replacement.zip");
        fs::write(&replacement, b"replacement").unwrap();
        fs::rename(&replacement, &archive).unwrap();
        let destination = root.join("unpacked");
        fs::create_dir(&destination).unwrap();
        let result = extract_zip_from(&mut file, &destination, &mut |_, _| {});
        let extracted = destination.join("jre/bin/java").is_file();
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_ok(), "the verified archive must remain readable: {result:?}");
        assert!(extracted, "extraction must use the verified descriptor, not the replacement path");
    }

    #[test]
    fn archive_metadata_does_not_hide_the_java_root() {
        let (store, _alone) = temp_store("archive-metadata");
        let java_root = store.join("jre");
        let executable = crate::runner::java_executable_file(&java_root);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"java").unwrap();
        fs::create_dir_all(store.join("__MACOSX")).unwrap();
        fs::write(store.join("__MACOSX/metadata"), b"metadata").unwrap();

        assert_eq!(java_archive_root(&store).unwrap(), Some(java_root));
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn archive_with_root_and_nested_java_is_rejected() {
        let (store, _alone) = temp_store("archive-multiple-java");
        let root_executable = crate::runner::java_executable_file(&store);
        fs::create_dir_all(root_executable.parent().unwrap()).unwrap();
        fs::write(root_executable, b"root java").unwrap();
        let nested = store.join("nested/jre");
        let nested_executable = crate::runner::java_executable_file(&nested);
        fs::create_dir_all(nested_executable.parent().unwrap()).unwrap();
        fs::write(nested_executable, b"nested java").unwrap();

        let error = java_archive_root(&store).unwrap_err();
        assert!(error.to_string().contains("multiple Java"), "{error}");
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn oversized_partial_download_cannot_cancel_the_free_space_check() {
        let (store, _alone) = temp_store("partial-space");
        let body = tar_gz(&java_path());
        let manifest = manifest(&body);
        let partial = partial_file(&store, &manifest);
        fs::create_dir_all(&store).unwrap();
        fs::write(&partial, vec![0; manifest.size as usize * 4 + 1]).unwrap();
        crate::system::pretend_free_space(Some(manifest.size * 3 - 1));

        let result = install(
            &store,
            &["http://127.0.0.1:1"],
            &manifest,
            true,
            &mut |_, _| {},
            &mut |_, _| {},
        );
        crate::system::pretend_free_space(None);
        crate::config::pretend_folder_of_its_own_end();
        let error = result.err().expect("the full disk must stop the install").to_string();
        let partial_preserved = partial.exists();
        fs::remove_dir_all(&store).unwrap();

        assert!(error.contains("Not enough disk space"), "{error}");
        assert!(partial_preserved, "the resumable download is preserved");
    }

    #[test]
    fn forgets_an_unfinished_download_when_asked() {
        let (store, _alone) = temp_store("fresh");
        let body = tar_gz(&java_path());
        let manifest = manifest(&body);
        let partial = partial_file(&store, &manifest);
        fs::create_dir_all(&store).unwrap();
        fs::write(&partial, b"damaged").unwrap();
        // The server is not contacted here: the old partial file is simply gone first.
        let _ = install(&store, &["http://127.0.0.1:1"], &manifest, false, &mut |_, _| {}, &mut |_, _| {});
        assert!(!partial.exists());
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn preserves_a_stray_java_at_the_installation_target() {
        let (store, _alone) = temp_store("stray-target");
        let body = tar_gz(&java_path());
        let offered = manifest(&body);
        let target = java_dir(&store, &offered);
        let executable = crate::runner::java_executable_file(&target);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"not ours").unwrap();
        fs::write(target.join("keep-me"), b"launcher runtime").unwrap();

        assert!(run(&store, body, &offered).is_err());
        assert_eq!(fs::read(&executable).unwrap(), b"not ours");
        assert_eq!(fs::read(target.join("keep-me")).unwrap(), b"launcher runtime");
        assert!(!store.join(CURRENT_FILE).exists(), "a stray runtime is not adopted as our installation");
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn installed_does_not_follow_store_or_updates_links() {
        let (store, _alone) = temp_store("installed-links");
        let body = tar_gz(&java_path());
        let offered = manifest(&body);
        fs::create_dir_all(&store).unwrap();
        let root = java_dir(&store, &offered);
        let executable = crate::runner::java_executable_file(&root);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"java").unwrap();
        fs::write(store.join(CURRENT_FILE), serde_json::to_vec(&offered).unwrap()).unwrap();
        assert!(installed(&store).is_some(), "the regular installation is the control case");

        let store_link = store.with_extension("store-link");
        std::os::unix::fs::symlink(&store, &store_link).unwrap();
        let through_store = installed(&store_link);

        let updates = store.join("updates");
        let external = store.with_extension("external-updates");
        fs::rename(&updates, &external).unwrap();
        std::os::unix::fs::symlink(&external, &updates).unwrap();
        let through_updates = installed(&store);

        crate::config::pretend_folder_of_its_own_end();
        let _ = fs::remove_file(&store_link);
        let _ = fs::remove_dir_all(&store);
        let _ = fs::remove_dir_all(&external);

        assert!(through_store.is_none(), "a symlinked store must not adopt its Java");
        assert!(through_updates.is_none(), "a symlinked updates folder must not adopt external Java");
    }

    #[cfg(unix)]
    #[test]
    fn install_rejects_a_symlinked_updates_folder() {
        let (store, _alone) = temp_store("updates-link");
        let outside = store.with_extension("outside");
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(store.join("updates").parent().unwrap()).unwrap();
        fs::create_dir_all(outside.join("updates")).unwrap();
        std::os::unix::fs::symlink(outside.join("updates"), store.join("updates")).unwrap();
        let body = tar_gz(&java_path());
        let offered = manifest(&body);

        let result = run(&store, body, &offered);
        let target = java_dir(&outside, &offered);
        let created_outside = target.exists();
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&store).unwrap();
        fs::remove_dir_all(&outside).unwrap();

        assert!(result.is_err(), "a symlinked updates folder must be rejected");
        assert!(!created_outside, "installation must not write through the updates symlink");
    }

    #[cfg(unix)]
    #[test]
    fn install_rejects_a_symlinked_owned_target() {
        let (store, _alone) = temp_store("target-link");
        let body = tar_gz(&java_path());
        let offered = manifest(&body);
        let target = java_dir(&store, &offered);
        let outside = store.with_extension("outside");
        let _ = fs::remove_dir_all(&outside);
        let executable = crate::runner::java_executable_file(&outside);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"outside").unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&outside, &target).unwrap();
        fs::write(store.join(CURRENT_FILE), serde_json::to_vec(&offered).unwrap()).unwrap();

        let result = run(&store, body, &offered);
        let link_preserved = fs::symlink_metadata(&target).is_ok_and(|metadata| metadata.file_type().is_symlink());
        let outside_preserved = executable.is_file();
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&store).unwrap();
        fs::remove_dir_all(&outside).unwrap();

        assert!(result.is_err(), "a symlink is not a regular owned Java directory");
        assert!(link_preserved, "the rejected target link must remain in place");
        assert!(outside_preserved, "the external runtime must not be changed");
    }

    #[test]
    fn installs_macos_layout_and_tracks_the_unfinished_marker_in_its_home() {
        let (store, _alone) = temp_store("macos-layout");
        let executable = if cfg!(windows) { "javaw.exe" } else { "java" };
        let body = tar_gz(&format!("jre/Contents/Home/bin/{executable}"));
        let offered = manifest(&body);
        let result = run(&store, body, &offered).unwrap();
        let root = java_dir(&store, &offered);

        assert_eq!(result.java_home, root.join("Contents").join("Home"));
        assert!(!result.java_home.join(UNFINISHED_FILE).exists());
        assert!(!root.join(UNFINISHED_FILE).exists());
        assert!(installed(&store).is_some());

        fs::write(result.java_home.join(UNFINISHED_FILE), b"").unwrap();
        assert!(installed(&store).is_none(), "an interrupted macOS installation is not usable");
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn installed_rejects_a_dangling_unfinished_marker_link() {
        let (store, _alone) = temp_store("unfinished-link");
        let body = tar_gz(&java_path());
        let offered = manifest(&body);
        run(&store, body, &offered).unwrap();
        let home = installed(&store).unwrap().java_home;
        std::os::unix::fs::symlink("missing-marker-target", home.join(UNFINISHED_FILE)).unwrap();

        let discovered = installed(&store);
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&store).unwrap();

        assert!(discovered.is_none(), "a dangling marker link must still mean unfinished");
    }

    #[test]
    fn rejects_path_traversal() {
        let (store, _alone) = temp_store("traversal");
        let body = tar_gz("../escaped");
        let manifest = manifest(&body);
        assert!(run(&store, body, &manifest).is_err());
        assert!(!store.join("escaped").exists());
        assert!(installed(&store).is_none());
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn never_installs_java_from_an_archive_with_another_checksum() {
        let (store, _alone) = temp_store("checksum");
        let body = tar_gz(&java_path());
        let mut other = manifest(&body);
        other.sha256 = "0".repeat(64);
        assert!(run(&store, body.clone(), &other).is_err());
        let folder = store.join(format!("updates/jre-27.0.1-{}", java_dir_suffix()));
        assert!(!folder.exists(), "nothing is unpacked");
        assert!(installed(&store).is_none());

        // The archive of another build under the name of this one: the same.
        let mut renamed = manifest(&body);
        renamed.filename = "jre-other.tar.gz".into();
        let wrong = tar_gz("../escaped");
        assert!(run(&store, wrong, &renamed).is_err());
        assert!(!store.join("escaped").exists());
        assert!(installed(&store).is_none());
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    /// Java of a launcher on this computer: `updates/jre-27.0.0.1-winX64`, without our manifest.
    #[cfg(windows)]
    fn launcher_java(store: &Path, version: &str) -> PathBuf {
        let home = store.join("updates").join(format!("jre-{version}-winX64"));
        fs::create_dir_all(home.join("bin")).unwrap();
        fs::write(home.join("bin").join("java.exe"), b"java").unwrap();
        fs::write(home.join("bin").join("javaw.exe"), b"java").unwrap();
        home
    }

    #[cfg(windows)]
    fn manifest_of(version: &str, body: &[u8]) -> Manifest {
        let mut manifest = manifest(body);
        manifest.version = version.into();
        manifest
    }

    #[cfg(windows)]
    #[test]
    fn installs_beside_a_java_in_use_and_asks_nobody_to_delete_anything() {
        let (store, _alone) = temp_store("in-use");
        let old = launcher_java(&store, "27.0.0.1");
        let body = tar_gz(&java_path());
        let new = manifest_of("27.0.1.1", &body);
        run(&store, body.clone(), &new).unwrap();
        assert!(old.join("bin").join("java.exe").is_file(), "the Java in use stays where it is");
        assert!(store.join("updates").join("jre-27.0.1.1-winX64").join("bin").join("javaw.exe").is_file());

        // The same version again: the old one is replaced, there is nothing else to run from.
        let same = manifest_of("27.0.1.1+2", &body);
        run(&store, body.clone(), &same).unwrap();
        // Build metadata does not change the folder name: the same version is replaced in place.
        assert!(store.join("updates").join("jre-27.0.1.1-winX64").join("bin").join("javaw.exe").is_file());
        assert!(!store.join("updates").join("jre-27.0.1.1+2-winX64").exists());
        assert_eq!(installed(&store).unwrap().manifest.version, "27.0.1.1+2");
        let leftovers: Vec<_> = fs::read_dir(&store)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(TEMP_PREFIX) || name.starts_with(REPLACED_PREFIX) || name.starts_with(PARTIAL_PREFIX))
            .collect();
        assert!(leftovers.is_empty(), "no leftovers: {leftovers:?}");
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn decides_which_java_in_use_may_stay() {
        let (store, _alone) = temp_store("may-stay");
        let new = store.join("updates").join("jre-27.0.1.1-winX64");
        fs::create_dir_all(&new).unwrap();
        // No Java of ours installed: whatever is there is the Java of the launcher.
        assert!(!may_stay_in_use(&store, &new));
        let body = tar_gz(&java_path());
        run(&store, body.clone(), &manifest_of("27.0.0.1", &body)).unwrap();
        assert!(may_stay_in_use(&store, &new), "our Java of another version is there");
        assert!(!may_stay_in_use(&store, &store.join("updates").join("jre-27.0.0.1-winX64")), "not for our own Java");
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[test]
    fn build_suffix_spellings_have_the_same_java_directory() {
        let store = Path::new("store");
        let body = tar_gz(&java_path());
        let mut plus = manifest(&body);
        plus.version = "27.0.1.1+5".into();
        let mut underscore = plus.clone();
        underscore.version = "27.0.1.1_5".into();
        let mut dashed = plus.clone();
        dashed.version = "27.0.1.1-5".into();
        let mut qualifier = plus.clone();
        qualifier.version = "27.0.1.1-beta".into();

        assert_eq!(java_dir(store, &plus), java_dir(store, &underscore));
        assert_eq!(java_dir(store, &plus), java_dir(store, &dashed));
        assert_ne!(java_dir(store, &plus), java_dir(store, &qualifier));
        assert!(java_dir(store, &underscore).ends_with(format!("jre-27.0.1.1-{}", java_dir_suffix())));
    }

    #[test]
    fn rejects_other_java_versions_and_paths() {
        let mut m = manifest(b"x");
        m.version = "25.0.1".into();
        assert!(m.validate().is_err());
        m.version = "27".into();
        m.filename = "../jre.zip".into();
        assert!(m.validate().is_err());
        for invalid in ["27.0.1.1+", "27.0.1.1-", "27..0", "27."] {
            m.version = invalid.into();
            m.filename = "jre.zip".into();
            assert!(m.validate().is_err(), "accepted malformed version {invalid}");
        }
    }
}
