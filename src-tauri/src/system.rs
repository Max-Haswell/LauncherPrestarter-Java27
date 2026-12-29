//! Small helpers around the operating system.
use anyhow::{bail, Result};
use std::{
    ffi::OsString,
    fs::{self, File, TryLockError},
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const LOCK_FILE: &str = "prestarter.lock";
/// Errors of the prestarter itself. The launcher has a log of its own.
pub const PRESTARTER_LOG: &str = "prestarter.log";
/// Every log and report of the prestarter is kept in this directory inside the game store.
pub const LOG_DIR: &str = "logs";
const MAX_LOG_SIZE: u64 = 100_000;

/// The directory for all prestarter and launcher logs, including previous launcher output.
pub fn log_dir(store: &Path) -> std::path::PathBuf {
    store.join(LOG_DIR)
}

/// Create the log directory and move logs written by older versions into it.
/// Existing logs are never overwritten: if a name is already used, the older file gets a
/// `.legacy-N.log` name. A file that is still locked is left for the next start.
pub fn prepare_logs(store: &Path) {
    #[cfg(test)]
    if !crate::config::may_touch(store) {
        return;
    }
    let directory = log_dir(store);
    // Never migrate logs through a link: rename/copy fallback could otherwise write into the
    // link target outside the game store.
    if fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return;
    }
    if fs::create_dir_all(&directory).is_err() {
        return;
    }
    for name in [PRESTARTER_LOG, "prestarter-launcher.log", "prestarter-launcher.previous.log"] {
        let source = store.join(name);
        if !crate::safe_fs::is_regular_file(&source) {
            continue;
        }
        let direct = directory.join(name);
        let destination = if fs::symlink_metadata(&direct).is_ok() {
            let stem = name.strip_suffix(".log").unwrap_or(name);
            let mut number = 1;
            loop {
                let candidate = directory.join(format!("{stem}.legacy-{number}.log"));
                if fs::symlink_metadata(&candidate).is_err() {
                    break candidate;
                }
                number += 1;
            }
        } else {
            direct
        };
        move_legacy_log(&source, &destination);
    }
}

fn move_legacy_log(source: &Path, destination: &Path) {
    // The shared operation uses create_new rather than rename: Unix rename would replace an
    // existing destination, which is exactly the data loss this migration must prevent.
    crate::safe_fs::move_without_overwrite(source, destination);
}

/// `None` if another prestarter is already working. The returned file keeps the lock.
/// A lock that cannot be created does not stop the launch.
pub fn lock_instance(store: &Path) -> Option<Option<File>> {
    #[cfg(test)]
    if !crate::config::in_pretend_or_alone() || !crate::config::may_touch(store) {
        return Some(None);
    }
    if fs::create_dir_all(store).is_err() || !crate::safe_fs::is_regular_directory(store) {
        return Some(None);
    }
    let file = crate::safe_fs::open_instance_lock(&store.join(LOCK_FILE));
    match file {
        Ok(file) => match file.try_lock() {
            Ok(()) => Some(Some(file)),
            Err(TryLockError::WouldBlock) => None,
            // An unknown lock error is not proof of ownership either. Follow the documented
            // fail-open behavior without claiming that this file holds the instance lock.
            Err(TryLockError::Error(_)) => Some(None),
        },
        Err(_) => Some(None),
    }
}

/// Set by the checks when the system cannot tell.
#[cfg(test)]
pub static PRETEND_NO_FREE_SPACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
static PRETEND_NO_FREE_SPACE_OF: std::sync::Mutex<Option<std::thread::ThreadId>> = std::sync::Mutex::new(None);

/// The checks say that the free space cannot be told: `thread` is the scene of the test.
#[cfg(test)]
pub fn pretend_no_free_space(thread: std::thread::ThreadId) {
    *PRETEND_NO_FREE_SPACE_OF.lock().unwrap() = Some(thread);
}

#[cfg(test)]
static PRETEND_FREE_SPACE_VALUE: std::sync::Mutex<Option<(std::thread::ThreadId, u64)>> =
    std::sync::Mutex::new(None);

/// Override free space for one test thread, for example to reproduce a full disk.
#[cfg(test)]
pub fn pretend_free_space(value: Option<u64>) {
    *PRETEND_FREE_SPACE_VALUE.lock().unwrap_or_else(|e| e.into_inner()) =
        value.map(|value| (std::thread::current().id(), value));
}

#[cfg(test)]
fn current_pretend_free_space() -> Option<u64> {
    PRETEND_FREE_SPACE_VALUE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .and_then(|(thread, free)| (thread == std::thread::current().id()).then_some(free))
}

/// Set by the checks: the texts a message box was asked to show. Never poisoned: a test that
/// failed cannot make the next one fail as well.
#[cfg(test)]
pub static BOXES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub fn forget_boxes() {
    BOXES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Free bytes available on the disk of an existing folder, if the system can tell.
#[cfg(windows)]
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(free) = current_pretend_free_space() {
        return Some(free);
    }
    // A test of a scene pretends that this cannot be told.
    #[cfg(test)]
    if crate::config::in_pretend() && !std::env::var_os("PRETEND_REAL_FREE_SPACE").is_some_and(|value| value == "1") {
        return None;
    }
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_for_caller: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }

    #[cfg(test)]
    if PRETEND_NO_FREE_SPACE.load(std::sync::atomic::Ordering::SeqCst)
        && *PRETEND_NO_FREE_SPACE_OF.lock().unwrap() == Some(std::thread::current().id())
    {
        return None;
    }
    // The real answer would depend on this computer: only the tests of the disk itself need it.
    #[cfg(test)]
    if !crate::config::in_pretend() && std::env::var_os("PRETEND_REAL_FREE_SPACE_BESIDE_SCENE").is_none() {
        return None;
    }
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0;
    // SAFETY: the path is null-terminated and `free` outlives the call; unused outputs may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(path.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
    };
    (ok != 0).then_some(free)
}

/// Free bytes available on Unix filesystems. The test scenes keep the old
/// deterministic behavior: only the disk tests opt into a real `statvfs` call.
#[cfg(unix)]
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(free) = current_pretend_free_space() {
        return Some(free);
    }
    #[cfg(test)]
    if crate::config::in_pretend() && !std::env::var_os("PRETEND_REAL_FREE_SPACE").is_some_and(|value| value == "1") {
        return None;
    }
    #[cfg(test)]
    if PRETEND_NO_FREE_SPACE.load(std::sync::atomic::Ordering::SeqCst)
        && *PRETEND_NO_FREE_SPACE_OF.lock().unwrap() == Some(std::thread::current().id())
    {
        return None;
    }
    #[cfg(test)]
    if !crate::config::in_pretend() && std::env::var_os("PRETEND_REAL_FREE_SPACE_BESIDE_SCENE").is_none() {
        return None;
    }

    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `path` is NUL-terminated and `stats` is a valid, writable statvfs value.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stats) } != 0 {
        return None;
    }
    let block_size = if stats.f_frsize == 0 { stats.f_bsize } else { stats.f_frsize };
    let blocks = u64::try_from(stats.f_bavail).ok()?;
    let block_size = u64::try_from(block_size).ok()?;
    Some(blocks.saturating_mul(block_size))
}

#[cfg(not(any(windows, unix)))]
pub fn free_space(_dir: &Path) -> Option<u64> {
    None
}

pub fn check_free_space(free: Option<u64>, needed: u64) -> Result<()> {
    match free {
        Some(free) if free < needed => bail!(
            "Not enough disk space: {} MB needed, {} MB free",
            needed.div_ceil(1_000_000),
            free / 1_000_000
        ),
        _ => Ok(()),
    }
}

fn release_property<'a>(release: &'a str, key: &str) -> Option<&'a str> {
    release.lines().find_map(|line| {
        let (name, value) = line.trim().split_once('=')?;
        (name.trim() == key).then(|| value.trim().trim_matches('"'))
    })
}

/// Whether complete platform metadata in a Java `release` file describes this computer.
/// Older and hand-copied runtimes may omit either property; that legacy metadata is not enough
/// to prove a mismatch and remains usable. A complete, explicitly different platform is not.
fn release_platform_matches(release: &str) -> bool {
    let (Some(os), Some(arch)) = (
        release_property(release, "OS_NAME"),
        release_property(release, "OS_ARCH"),
    ) else {
        return true;
    };
    let os = os.to_ascii_lowercase();
    let os_matches = match std::env::consts::OS {
        "windows" => os == "windows" || os.starts_with("windows "),
        "linux" => os == "linux",
        "macos" => matches!(os.as_str(), "darwin" | "mac os x" | "macos"),
        _ => true,
    };
    let arch = arch.to_ascii_lowercase();
    let arch_matches = match std::env::consts::ARCH {
        "x86_64" => arch == "x86_64" || arch == "amd64",
        "aarch64" => arch == "aarch64" || arch == "arm64",
        current => arch.as_str() == current,
    };
    os_matches && arch_matches
}

/// The Java home inside `updates/jre-27*` of a folder, e.g. `C:\Games\Haswell.Test`.
/// Candidates are tried from newest to oldest: an incomplete newest folder must not hide an
/// older runtime that can actually be started. The returned path is the real Java home, so the
/// macOS `Contents/Home` layout is handled as well.
fn compatible_java_release(home: &Path) -> bool {
    // Older launchers and hand-copied runtimes do not always have a release file. Only a
    // genuinely missing file gets that legacy fallback. A link, unreadable file, or malformed
    // metadata is not proof of Java 27 and must not hide an older usable runtime.
    let release = match crate::safe_fs::read(&home.join("release")) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(release) => release,
            Err(_) => return false,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
        Err(_) => return false,
    };
    java_release_version(&release).is_some_and(|version| {
        version
            .split(['.', '+', '-', '_'])
            .next()
            .and_then(|part| part.parse::<u32>().ok())
            == Some(crate::config::JAVA_FEATURE_VERSION)
    }) && release_platform_matches(&release)
}

pub fn find_java_in(dir: &Path) -> Option<std::path::PathBuf> {
    let updates = dir.join("updates");
    if !crate::safe_fs::is_regular_directory(dir)
        || !crate::safe_fs::is_regular_directory(&updates)
    {
        return None;
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(updates.as_path()).ok()?.flatten() {
        names.push(entry.file_name());
    }
    for name in java27_candidates(&names).into_iter().rev() {
        if let Some(home) = crate::runner::java_home_in(&updates.join(name))
            .filter(|home| compatible_java_release(home))
        {
            return Some(home);
        }
    }
    None
}

/// Java 27 that is already unpacked directly in the game store, including a complete runtime
/// left by an older Prestarter as `jre-own-<pid>`. Unlike `updates`, this location is not treated
/// by the Launcher as a server-managed Java update.
pub fn find_existing_java_in_store(dir: &Path) -> Option<std::path::PathBuf> {
    if !fs::symlink_metadata(dir).is_ok_and(|metadata| {
        metadata.is_dir() && !metadata.file_type().is_symlink()
    }) {
        return None;
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_ascii_lowercase();
        let versioned = crate::runner::is_java27_name(&lower);
        let legacy = lower.strip_prefix("jre-own-").is_some_and(|pid| pid.parse::<u32>().is_ok());
        if versioned || legacy {
            names.push(name);
        }
    }
    names.sort_by(|left, right| natural_cmp(&left.to_string_lossy(), &right.to_string_lossy()));
    for name in names.into_iter().rev() {
        let root = dir.join(name);
        let Some(home) = crate::runner::java_home_in(&root) else {
            continue;
        };
        // Use the same rule as `updates`: older runtimes may not have a release file, but an
        // explicit different Java major must not be selected from a `jre-27*`/legacy name.
        if compatible_java_release(&home) {
            return Some(home);
        }
    }
    None
}

/// Java that is already present, without requiring a Prestarter installation manifest.
/// The working store comes first. A standalone EXE may also have its own Java beside it;
/// that is considered system Java and is ignored when `use_system` is false.
/// This is a read-only fallback: the caller must not delete or replace this Java.
pub fn find_existing_java(store: &Path, use_system: bool) -> Option<std::path::PathBuf> {
    let executable = std::env::current_exe().ok();
    find_existing_java_at(store, executable.as_deref(), use_system)
}

fn find_existing_java_at(store: &Path, executable: Option<&Path>, use_system: bool) -> Option<std::path::PathBuf> {
    // Prefer a complete runtime beside `updates`: the Launcher will not try to update it as a
    // server directory. Then retain the existing read-only fallback for older installations.
    if let Some(java_home) = find_existing_java_in_store(store).or_else(|| find_java_in(store)) {
        return Some(java_home);
    }
    if !use_system {
        return None;
    }
    let executable = executable?.parent()?;
    find_existing_java_in_store(executable).or_else(|| find_java_in(executable))
}

/// Compare names naturally: numeric runs are versions or PIDs, not strings.
/// Thus `27.0.10` is newer than `27.0.2`, and legacy copy 10 is newer than copy 9.
fn natural_cmp(left: &str, right: &str) -> std::cmp::Ordering {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let (mut i, mut j) = (0, 0);
    while i < left.len() && j < right.len() {
        if left[i].is_ascii_digit() && right[j].is_ascii_digit() {
            let left_start = i;
            let right_start = j;
            while i < left.len() && left[i].is_ascii_digit() {
                i += 1;
            }
            while j < right.len() && right[j].is_ascii_digit() {
                j += 1;
            }
            let left_number: String = left[left_start..i].iter().collect();
            let right_number: String = right[right_start..j].iter().collect();
            let left_significant = left_number.trim_start_matches('0');
            let right_significant = right_number.trim_start_matches('0');
            let ordering = left_significant
                .len()
                .cmp(&right_significant.len())
                .then_with(|| left_significant.cmp(right_significant));
            if ordering.is_ne() {
                return ordering;
            }
            continue;
        }
        let ordering = left[i].cmp(&right[j]);
        if ordering.is_ne() {
            return ordering;
        }
        i += 1;
        j += 1;
    }
    left.len().cmp(&right.len())
}

/// `jre-27*` folder names, ordered from oldest to newest.
fn java27_candidates(names: &[OsString]) -> Vec<OsString> {
    let mut candidates: Vec<OsString> = names
        .iter()
        .filter(|name| crate::runner::is_java27_name(&name.to_string_lossy()))
        .cloned()
        .collect();
    candidates.sort_by(|left, right| natural_cmp(&left.to_string_lossy(), &right.to_string_lossy()));
    candidates
}

/// Newest `jre-27*` folder name.
#[cfg(test)]
fn java27_in(names: &[OsString]) -> Option<OsString> {
    java27_candidates(names).pop()
}

/// The installed launcher of this computer: its `javaw.exe` is running this prestarter, or it lies
/// in the same folder as the game, e.g. `C:\Games\Haswell.Test` for `C:\Games\Haswell.Test-Prestarter.exe`.
/// A player who has the launcher of this game must not get a second Java:
/// the one next to it is used instead.
pub fn find_launcher_java(ours: &Path) -> Option<crate::runner::LauncherJava> {
    #[cfg(test)]
    if !crate::config::in_pretend() || !crate::config::may_touch(ours) {
        return None;
    }
    // A scene already describes the installed launcher on every platform. Do not require a
    // real running Java (or a real executable) to find its pretend Java.
    #[cfg(test)]
    if let Some(launcher_dir) = crate::config::pretend_system_dir() {
        if let Some(java_home) = find_java_in(&launcher_dir) {
            return find_java_beside(java_home.join("bin"), launcher_dir, ours);
        }
    }
    let (java_bin, launcher_dir) = running_javaw()
        .and_then(|javaw| folders_of_the_running_java(&javaw))
        .or_else(|| launcher_beside_store(ours))?;
    find_java_beside(java_bin, launcher_dir, ours)
}

/// The launcher installed in the folder of the game: `Haswell.Test.exe` or `Launcher.exe`
/// next to the folder `Haswell.Test`, which holds `ours`, with Java 27 in `updates`.
fn launcher_beside_store(ours: &Path) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let launcher_dir = ours.parent()?;
    let wanted = ["Haswell.Test.exe", "Launcher.exe"];
    let has_launcher = fs::read_dir(launcher_dir).ok()?.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        wanted.iter().any(|wanted| wanted.to_ascii_lowercase() == name) && entry.path().is_file()
    });
    if !has_launcher {
        return None;
    }
    let home = find_java_in(launcher_dir)?;
    Some((home.join("bin"), launcher_dir.to_path_buf()))
}

/// The `bin` folder of the `javaw.exe` that runs this prestarter.
#[cfg(windows)]
fn running_javaw() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if crate::config::in_pretend() {
        return crate::config::system_dir_of_the_launcher().map(|bin| bin.join("javaw.exe"));
    }
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleFileNameW(module: *mut std::ffi::c_void, file: *mut u16, size: u32) -> u32;
    }
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: the buffer is valid for its whole length; the result never exceeds it.
    let length = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return None;
    }
    Some(std::ffi::OsString::from_wide(&buffer[..length]).into())
}

#[cfg(not(windows))]
fn running_javaw() -> Option<std::path::PathBuf> {
    None
}

/// `…\updates\jre-27…\bin\javaw.exe` → its `bin` folder and the folder of the launcher.
/// A standalone Prestarter EXE is not a running Java: only accept the complete Java layout
/// instead of deriving a fictitious Java home from an arbitrary executable path.
fn folders_of_the_running_java(javaw: &Path) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    if !javaw.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("javaw.exe")) {
        return None;
    }
    let java_bin = javaw.parent()?;
    if !java_bin.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("bin")) {
        return None;
    }
    let java_home = java_bin.parent()?;
    if !java_home.file_name().is_some_and(|name| {
        crate::runner::is_java27_name(&name.to_string_lossy())
    }) || !compatible_java_release(&java_home)
    {
        return None;
    }
    let updates = java_home.parent()?;
    if !updates.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("updates")) {
        return None;
    }
    let launcher_dir = updates.parent()?;
    Some((java_bin.to_path_buf(), launcher_dir.to_path_buf()))
}

/// Folder of the launcher whose `javaw.exe` is running this prestarter: Java is in its `updates`.
#[cfg(windows)]
fn running_java_home() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if crate::config::in_pretend() {
        return crate::config::system_dir_of_the_launcher();
    }
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleFileNameW(module: *mut std::ffi::c_void, file: *mut u16, size: u32) -> u32;
    }
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: the buffer is valid for its whole length; the result never exceeds it.
    let length = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return None;
    }
    Some(std::ffi::OsString::from_wide(&buffer[..length]).into()).and_then(|java: std::path::PathBuf| java.parent().map(Path::to_path_buf))
}

#[cfg(not(windows))]
fn running_java_home() -> Option<std::path::PathBuf> {
    None
}

/// Java 27 in `updates` next to `launcher_dir`, if it is not the Java in `ours` itself.
fn find_java_beside(java_bin: std::path::PathBuf, launcher_dir: std::path::PathBuf, ours: &Path) -> Option<crate::runner::LauncherJava> {
    let launcher_dir = launcher_dir.canonicalize().unwrap_or(launcher_dir);
    let java_home = java_bin.parent().map(Path::to_path_buf)?;
    // Canonicalize both sides for the comparison: on Windows `canonicalize` may add the
    // `\\?\\` prefix. Keep the original path for the command line and for the caller.
    let comparable_java_home = java_home.canonicalize().unwrap_or_else(|_| java_home.clone());
    let comparable_ours = ours.canonicalize().unwrap_or_else(|_| ours.to_path_buf());
    // Only Java in the very same store is our own installation. A parent folder of the
    // store is not the store, and must not hide the launcher's Java.
    let own_updates = comparable_ours.join("updates");
    (!comparable_java_home.starts_with(&own_updates)).then_some(crate::runner::LauncherJava { java_home, launcher_dir })
}

/// `JAVA_VERSION="27.0.1.1"` → `Some("27.0.1.1")` in the `release` file of a Java.
pub fn java_release_version(release: &str) -> Option<String> {
    release.lines().find_map(|line| {
        let value = line.trim().strip_prefix("JAVA_VERSION=")?.trim().trim_matches('"');
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// Split a Java version into its base and optional build metadata. `+` and `_` are build
/// separators; a numeric `-5` spelling is accepted as well. An alphabetic qualifier such as
/// `-beta` or `-ea` remains part of the base version and must not be treated as a build number.
pub(crate) fn version_parts(version: &str) -> (&str, Option<String>) {
    let metadata = version.find(['+', '_']);
    // The last dash can introduce a numeric build after an alphabetic qualifier, as in
    // `27.0.1.1-beta-5`; an earlier dash belongs to that qualifier instead.
    let dashed_build = version.rfind('-').filter(|index| {
        *index + 1 < version.len() && version[*index + 1..].bytes().all(|b| b.is_ascii_digit())
    });
    let index = match (metadata, dashed_build) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(index), None) | (None, Some(index)) => Some(index),
        (None, None) => None,
    };
    if let Some(index) = index {
        (
            &version[..index],
            Some(version[index + 1..].replace('_', "+").to_ascii_lowercase()),
        )
    } else {
        (version, None)
    }
}

/// Compare Java versions without making build metadata asymmetric. A release file that
/// omits the build suffix can denote the same runtime as a manifest that includes it,
/// in either direction. Two different explicit builds remain different versions.
pub fn versions_match(existing: &str, offered: &str) -> bool {
    let (existing_base, existing_build) = version_parts(existing);
    let (offered_base, offered_build) = version_parts(offered);
    existing_base == offered_base
        && match (existing_build, offered_build) {
            (Some(existing), Some(offered)) => {
                !existing.is_empty() && !offered.is_empty() && existing == offered
            }
            (Some(build), None) | (None, Some(build)) => !build.is_empty(),
            (None, None) => true,
        }
}

/// Whether this Java is the one the server offers. `JAVA_VERSION` usually omits the build
/// suffix (`27.0.1.1`), while a release manifest can contain it (`27.0.1.1+5`).
pub fn same_java(java_home: &Path, offered: &crate::download::Manifest) -> bool {
    let Ok(bytes) = crate::safe_fs::read(&java_home.join("release")) else {
        return false;
    };
    let Ok(release) = String::from_utf8(bytes) else {
        return false;
    };
    java_release_version(&release).is_some_and(|version| versions_match(&version, &offered.version))
        && release_platform_matches(&release)
}

/// Append a line with the time and version to `logs/prestarter.log`.
pub fn log(store: &Path, message: &str) {
    #[cfg(test)]
    if !crate::config::may_touch(store) {
        return;
    }
    // Logging is also an entry point used by checks and by early error paths. Migrate old
    // files here as well, so those paths cannot leave reports beside the new log directory.
    prepare_logs(store);
    let too_big = fs::symlink_metadata(log_dir(store).join(PRESTARTER_LOG))
        .is_ok_and(|m| m.is_file() && m.len() > MAX_LOG_SIZE);
    append_line(store, PRESTARTER_LOG, too_big, message);
}

/// The same in the `logs` folder of `prestarter-folder-cannot-be-used` beside this file, for the
/// case that the folder of the game itself cannot be used: the reason is never lost.
pub fn log_beside_this_file(message: &str) {
    let fallback = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|folder| folder.join("prestarter-folder-cannot-be-used")))
        .unwrap_or_else(|| Path::new("prestarter-folder-cannot-be-used").to_path_buf());
    append_line(&fallback, PRESTARTER_LOG, false, message);
}

fn append_line(store: &Path, name: &str, too_big: bool, message: &str) {
    #[cfg(test)]
    if !crate::config::may_touch(store) {
        return;
    }
    let directory = log_dir(store);
    let path = directory.join(name);
    // The logs directory itself must not redirect all subsequent writes elsewhere.
    if fs::symlink_metadata(&directory).is_ok_and(|m| m.file_type().is_symlink()) {
        return;
    }
    let _ = fs::create_dir_all(&directory);
    if fs::symlink_metadata(&directory).is_ok_and(|m| m.file_type().is_symlink()) {
        return;
    }
    let opened = if too_big {
        crate::safe_fs::open_truncate(&path)
    } else {
        crate::safe_fs::open_append(&path)
    };
    if let Ok(mut file) = opened {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = writeln!(
            file,
            "{} v{} {message}",
            format_utc(seconds),
            env!("CARGO_PKG_VERSION")
        );
    }
}

/// `YYYY-MM-DD HH:MM:SS UTC` without a date library.
fn format_utc(seconds: u64) -> String {
    let (days, time) = (seconds / 86_400, seconds % 86_400);
    // Days to civil date, years starting in March.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

/// Used when there is no window to show the error in.
#[cfg(windows)]
pub fn message_box(text: &str) {
    // Never a real window in the checks: only a test of a scene records what would be shown.
    #[cfg(test)]
    {
        #[allow(unreachable_code)]
        if cfg!(test) {
            if crate::config::in_pretend() {
                BOXES.lock().unwrap_or_else(|e| e.into_inner()).push(text.to_string());
            } else {
                eprintln!("{text}");
            }
            return;
        }
    }
    if !cfg!(windows) {
        return;
    }
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(window: *const u8, text: *const u16, title: *const u16, kind: u32) -> i32;
    }

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide("Haswell.Test Launcher"));
    const MB_ICONERROR: u32 = 0x10;
    // SAFETY: both strings are null-terminated and outlive the call.
    unsafe { MessageBoxW(std::ptr::null(), text.as_ptr(), title.as_ptr(), MB_ICONERROR) };
}

#[cfg(not(windows))]
pub fn message_box(text: &str) {
    #[cfg(test)]
    if crate::config::in_pretend() {
        BOXES.lock().unwrap_or_else(|e| e.into_inner()).push(text.to_string());
        return;
    }
    #[allow(unreachable_code)]
    eprintln!("{text}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn formats_dates() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_utc(951_782_400 + 3723), "2000-02-29 01:02:03 UTC");
        assert_eq!(format_utc(1_798_761_599), "2026-12-31 23:59:59 UTC");
    }

    #[test]
    fn reports_a_full_disk() {
        std::env::set_var("PRETEND_REAL_FREE_SPACE", "1");
        std::env::set_var("PRETEND_REAL_FREE_SPACE_BESIDE_SCENE", "1");
        #[cfg(windows)]
        assert!(free_space(&std::env::temp_dir()).is_some_and(|free| free > 0));
        std::env::remove_var("PRETEND_REAL_FREE_SPACE");
        std::env::remove_var("PRETEND_REAL_FREE_SPACE_BESIDE_SCENE");
        assert!(check_free_space(None, u64::MAX).is_ok());
        assert!(check_free_space(Some(10), 10).is_ok());
        assert!(check_free_space(Some(9), 10).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn log_write_does_not_follow_a_symbolic_link() {
        let _alone = crate::config::pretend_no_launcher();
        let root = std::env::temp_dir().join(format!("prestarter-test-log-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("logs")).unwrap();
        crate::config::pretend_folder_of_its_own(&root);
        let outside = root.join("outside");
        let original = vec![b'x'; 100_001];
        fs::write(&outside, &original).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("logs").join(PRESTARTER_LOG)).unwrap();

        log(&root, "must not be written");
        let contents = fs::read(&outside).unwrap();
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(contents, original, "a log link must not truncate or append to its target");
    }

    #[cfg(unix)]
    #[test]
    fn prepare_logs_does_not_migrate_through_a_symlinked_directory() {
        let _alone = crate::config::pretend_no_launcher();
        let root = std::env::temp_dir().join(format!("prestarter-test-log-dir-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("outside")).unwrap();
        fs::write(root.join(PRESTARTER_LOG), b"legacy").unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join(LOG_DIR)).unwrap();
        crate::config::pretend_folder_of_its_own(&root);

        prepare_logs(&root);

        let source_contents = fs::read(root.join(PRESTARTER_LOG)).ok();
        let outside_log = root.join("outside").join(PRESTARTER_LOG);
        let outside_exists = outside_log.exists();
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&root).unwrap();

        assert!(!outside_exists, "a legacy log must not be moved into the link target");
        assert_eq!(source_contents.as_deref(), Some(&b"legacy"[..]), "the source log must remain in the store");
    }

    #[test]
    fn allows_only_one_instance() {
        // The second instance may start the launcher for a moment while this one is ended:
        // in this test that start must never be a real one.
        let _no_launcher = crate::config::pretend_no_launcher();
        let store = std::env::temp_dir().join(format!("prestarter-test-lock-{}", std::process::id()));
        crate::config::pretend_folder_of_its_own(&store);
        let first = lock_instance(&store);
        assert!(matches!(first, Some(Some(_))));
        assert!(lock_instance(&store).is_none());
        drop(first);
        assert!(lock_instance(&store).is_some());
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(store).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn lock_does_not_follow_a_symlinked_store() {
        let _alone = crate::config::pretend_no_launcher();
        let root = std::env::temp_dir().join(format!("prestarter-test-lock-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let outside = root.join("outside");
        let store = root.join("store-link");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, &store).unwrap();
        crate::config::pretend_folder_of_its_own(&store);

        let result = lock_instance(&store);
        let outside_lock = outside.join(LOCK_FILE).exists();

        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(&root).unwrap();
        assert!(matches!(result, Some(None)), "a symlinked store must not acquire an instance lock");
        assert!(!outside_lock, "the lock must not be created in the link target");
    }

    #[test]
    fn reads_java_version_from_release_file() {
        let release = "IMPLEMENTOR=\"BellSoft\"\nJAVA_VERSION=\"27.0.1.1\"\nOS_ARCH=\"x86_64\"";
        assert_eq!(java_release_version(release).as_deref(), Some("27.0.1.1"));
        assert_eq!(java_release_version("OS_ARCH=\"x86_64\""), None);
    }

    #[test]
    fn normalizes_java_build_suffixes_symmetrically() {
        assert!(versions_match("27.0.1.1", "27.0.1.1+5"));
        assert!(versions_match("27.0.1.1+5", "27.0.1.1"));
        assert!(versions_match("27.0.1.1+5", "27.0.1.1_5"));
        assert!(versions_match("27.0.1.1-5", "27.0.1.1+5"));
        assert!(versions_match("27.0.1.1", "27.0.1.1-5"));
        assert!(versions_match("27.0.1.1-beta+5", "27.0.1.1-beta_5"));
        assert!(versions_match("27.0.1.1-beta-5", "27.0.1.1-beta+5"));
        assert_eq!(
            version_parts("27.0.1.1-beta-5"),
            ("27.0.1.1-beta", Some("5".to_string()))
        );
        assert!(!versions_match("27.0.1.1-beta", "27.0.1.1"));
        assert!(!versions_match("27.0.1.1-ea", "27.0.1.1+5"));
        assert!(!versions_match("27.0.1.1-5", "27.0.1.1-6"));
        assert!(!versions_match("27.0.1.1+5", "27.0.1.1+6"));
        assert!(!versions_match("27.0.1.1+", "27.0.1.1"));
        assert!(!versions_match("27.0.1.1+", "27.0.1.1+"));
        assert!(!versions_match("27.0.1.1", "27.0.2"));
    }

    #[test]
    fn picks_java_27_folder() {
        let names: Vec<OsString> = [
            "Haswell.Test.jar",
            "jre-27.0.1.1-winX64",
            "jre-27.0.1.1-winX64.json",
            "jre-21.0.2-winX64",
            "jre-270.0.1-winX64",
            "jre-27foreign",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(java27_in(&names), Some(OsString::from("jre-27.0.1.1-winX64")));
        assert_eq!(java27_in(&[]), None);
    }

    #[test]
    fn orders_java_versions_and_legacy_copies_numerically() {
        let names: Vec<OsString> = ["jre-27.0.2-winX64", "jre-27.0.10-winX64", "jre-27.0.1-winX64"]
            .iter()
            .map(OsString::from)
            .collect();
        assert_eq!(java27_in(&names), Some(OsString::from("jre-27.0.10-winX64")));
        assert!(natural_cmp("jre-own-10", "jre-own-9").is_gt());
        assert!(natural_cmp("jre-27.0.10-winX64", "jre-27.0.2-winX64").is_gt());
    }

    #[test]
    fn finds_the_numerically_newest_complete_java() {
        let root = std::env::temp_dir().join(format!("prestarter-test-find-numeric-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for version in ["27.0.2", "27.0.10"] {
            let java = crate::runner::java_executable_file(&root.join("updates").join(format!("jre-{version}-winX64")));
            fs::create_dir_all(java.parent().unwrap()).unwrap();
            fs::write(java, b"java").unwrap();
        }
        assert!(find_java_in(&root).is_some_and(|home| home.ends_with("jre-27.0.10-winX64")));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn release_symlink_is_not_trusted_for_java_discovery() {
        let root = std::env::temp_dir().join(format!("prestarter-test-release-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("updates").join("jre-27.0.1-winX64");
        let executable = crate::runner::java_executable_file(&home);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"java").unwrap();
        let outside = root.join("outside-release");
        fs::write(&outside, "JAVA_VERSION=\"27.0.1\"\n").unwrap();
        std::os::unix::fs::symlink(&outside, home.join("release")).unwrap();
        let offered = crate::download::Manifest {
            version: "27.0.1".into(),
            filename: "jre.tar.gz".into(),
            size: 1,
            sha256: "0".repeat(64),
        };

        let discovered = find_java_in(&root);
        let same = same_java(&home, &offered);
        let contents = fs::read(&outside).unwrap();
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(discovered, None, "a link must not supply Java version metadata");
        assert!(!same, "a link must not make another runtime match the offer");
        assert_eq!(contents, b"JAVA_VERSION=\"27.0.1\"\n");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_store_and_updates_are_not_scanned() {
        let root = std::env::temp_dir().join(format!("prestarter-test-java-dir-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = root.join("store");
        let outside = root.join("outside");
        let home = outside.join("updates").join("jre-27.0.1.1-linux-amd64");
        let executable = crate::runner::java_executable_file(&home);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"java").unwrap();
        fs::create_dir_all(&store).unwrap();
        std::os::unix::fs::symlink(outside.join("updates"), store.join("updates")).unwrap();
        let store_link = root.join("store-link");
        std::os::unix::fs::symlink(&store, &store_link).unwrap();

        let discovered = find_java_in(&store);
        let legacy_discovered = find_existing_java_in_store(&store_link);
        let owned_folders = crate::runner::our_java_folders(&store);
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(discovered, None, "a symlinked updates folder must not expose an external Java");
        assert_eq!(legacy_discovered, None, "a symlinked store must not expose an external Java");
        assert!(owned_folders.is_empty(), "cleanup/discovery must not scan a symlinked updates folder");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_store_is_not_scanned_for_updates_java() {
        let root = std::env::temp_dir().join(format!("prestarter-test-store-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = root.join("store");
        let home = store.join("updates").join(format!("jre-27.0.1.1-{}", crate::config::java_dir_suffix()));
        let executable = crate::runner::java_executable_file(&home);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"java").unwrap();
        let store_link = root.join("store-link");
        std::os::unix::fs::symlink(&store, &store_link).unwrap();

        let discovered = find_java_in(&store_link);
        let owned_folders = crate::runner::our_java_folders(&store_link);
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(discovered, None, "a symlinked store must not expose updates Java");
        assert!(owned_folders.is_empty(), "owned-Java discovery must not scan through a store link");
    }

    #[test]
    fn rejects_non_utf8_release_metadata_for_discovery() {
        let root = std::env::temp_dir().join(format!("prestarter-test-release-utf8-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let older = root.join("updates").join("jre-27.0.1-winX64");
        let newer = root.join("updates").join("jre-27.0.2-winX64");
        for home in [&older, &newer] {
            let executable = crate::runner::java_executable_file(home);
            fs::create_dir_all(executable.parent().unwrap()).unwrap();
            fs::write(&executable, b"java").unwrap();
        }
        fs::write(older.join("release"), "JAVA_VERSION=\"27.0.1\"\n").unwrap();
        // The valid-looking first line must not make malformed metadata trustworthy.
        fs::write(newer.join("release"), b"JAVA_VERSION=\"28.0.1\"\n\xff").unwrap();

        let discovered = find_java_in(&root);
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(discovered, Some(older), "malformed metadata must not select the newer runtime");
    }

    #[test]
    fn same_java_rejects_trailing_invalid_utf8() {
        let root = std::env::temp_dir().join(format!("prestarter-test-release-utf8-match-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("updates").join("jre-27.0.1-winX64");
        let executable = crate::runner::java_executable_file(&home);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"java").unwrap();
        fs::write(home.join("release"), b"JAVA_VERSION=\"27.0.1\"\n\xff").unwrap();
        let offered = crate::download::Manifest {
            version: "27.0.1".into(),
            filename: "jre.tar.gz".into(),
            size: 1,
            sha256: "0".repeat(64),
        };

        let same = same_java(&home, &offered);
        fs::remove_dir_all(&root).unwrap();

        assert!(!same, "a malformed release file must not prove a version match");
    }

    #[test]
    fn rejects_a_runtime_with_different_platform_metadata() {
        let root = std::env::temp_dir().join(format!("prestarter-test-platform-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let older = root.join("updates").join("jre-27.0.1-winX64");
        let newer = root.join("updates").join("jre-27.0.2-winX64");
        for home in [&older, &newer] {
            let executable = crate::runner::java_executable_file(home);
            fs::create_dir_all(executable.parent().unwrap()).unwrap();
            fs::write(executable, b"java").unwrap();
        }
        // Missing platform properties are retained for old hand-copied runtimes.
        fs::write(older.join("release"), "JAVA_VERSION=\"27.0.1\"\n").unwrap();
        let wrong_os = if cfg!(windows) { "Linux" } else { "Windows" };
        let wrong_arch = if cfg!(target_arch = "aarch64") { "x86_64" } else { "aarch64" };
        fs::write(
            newer.join("release"),
            format!("JAVA_VERSION=\"27.0.2\"\nOS_NAME=\"{wrong_os}\"\nOS_ARCH=\"{wrong_arch}\"\n"),
        )
        .unwrap();
        let offered = crate::download::Manifest {
            version: "27.0.2".into(),
            filename: "jre.tar.gz".into(),
            size: 1,
            sha256: "0".repeat(64),
        };

        let discovered = find_java_in(&root);
        let same = same_java(&newer, &offered);
        fs::remove_dir_all(root).unwrap();

        assert_eq!(discovered, Some(older), "a different platform must not hide an older usable runtime");
        assert!(!same, "the same Java version on another platform is not a match");
    }

    #[test]
    fn skips_a_jre27_folder_whose_release_is_another_java() {
        let root = std::env::temp_dir().join(format!("prestarter-test-wrong-release-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let older = root.join("updates").join("jre-27.0.1-winX64");
        let newer = root.join("updates").join("jre-27.0.2-winX64");
        for home in [&older, &newer] {
            let executable = crate::runner::java_executable_file(home);
            fs::create_dir_all(executable.parent().unwrap()).unwrap();
            fs::write(executable, b"java").unwrap();
        }
        fs::write(older.join("release"), "JAVA_VERSION=\"27.0.1\"\n").unwrap();
        fs::write(newer.join("release"), "JAVA_VERSION=\"28.0.1\"\n").unwrap();

        assert_eq!(find_java_in(&root), Some(older));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn running_javaw_must_also_match_its_release_file() {
        let root = std::env::temp_dir().join(format!("prestarter-test-running-release-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("updates").join("jre-27.0.1-winX64");
        let javaw = home.join("bin").join("javaw.exe");
        fs::create_dir_all(javaw.parent().unwrap()).unwrap();
        fs::write(&javaw, b"javaw").unwrap();
        fs::write(home.join("release"), "JAVA_VERSION=\"28.0.1\"\n").unwrap();

        assert_eq!(folders_of_the_running_java(&javaw), None);
        fs::write(home.join("release"), "JAVA_VERSION=\"27.0.1\"\n").unwrap();
        assert!(folders_of_the_running_java(&javaw).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn skips_an_incomplete_newest_java_folder() {
        let root = std::env::temp_dir().join(format!("prestarter-test-find-complete-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let updates = root.join("updates");
        let older = updates.join("jre-27.0.0.1-winX64");
        let newer = updates.join("jre-27.0.2-winX64");
        let older_java = crate::runner::java_executable_file(&older);
        fs::create_dir_all(older_java.parent().unwrap()).unwrap();
        fs::write(&older_java, b"java").unwrap();
        fs::create_dir_all(&newer).unwrap();

        assert_eq!(find_java_in(&root), Some(older));

        let newer_java = crate::runner::java_executable_file(&newer);
        fs::create_dir_all(newer_java.parent().unwrap()).unwrap();
        fs::write(&newer_java, b"java").unwrap();
        assert_eq!(find_java_in(&root), Some(newer));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn finds_the_actual_home_in_macos_layouts() {
        let root = std::env::temp_dir().join(format!("prestarter-test-macos-discovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let updates_root = root.join("updates").join("jre-27.0.1.1-winX64");
        let updates_home = updates_root.join("Contents").join("Home");
        let updates_java = crate::runner::java_executable_file(&updates_home);
        fs::create_dir_all(updates_java.parent().unwrap()).unwrap();
        fs::write(&updates_java, b"java").unwrap();
        fs::write(updates_home.join("release"), "JAVA_VERSION=\"27.0.1.1\"\n").unwrap();
        assert_eq!(find_java_in(&root), Some(updates_home));

        let store = root.join("store");
        let legacy_root = store.join("jre-own-1234");
        let legacy_home = legacy_root.join("Contents").join("Home");
        let legacy_java = crate::runner::java_executable_file(&legacy_home);
        fs::create_dir_all(legacy_java.parent().unwrap()).unwrap();
        fs::write(&legacy_java, b"java").unwrap();
        fs::write(legacy_home.join("release"), "JAVA_VERSION=\"27.0.1.1\"\n").unwrap();
        assert_eq!(find_existing_java_in_store(&store), Some(legacy_home));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ignores_standalone_exe_when_finding_running_java() {
        // A Prestarter started from the desktop is not a running javaw.exe. Treating its
        // path as Java used to produce a fictitious ...\\bin\\javaw.exe below the user folder.
        let standalone = PathBuf::from("home")
            .join("Max_Haswell")
            .join("Desktop")
            .join("Haswell.Test.exe");
        assert_eq!(folders_of_the_running_java(&standalone), None);

        let javaw = PathBuf::from("Games")
            .join("Haswell.Test")
            .join("updates")
            .join("jre-27.0.1.1-winX64")
            .join("bin")
            .join("javaw.exe");
        assert!(folders_of_the_running_java(&javaw).is_some());
    }

    #[test]
    fn finds_existing_java_without_using_the_exe_as_java_home() {
        let root = std::env::temp_dir().join(format!("prestarter-test-existing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = root.join("Games").join("Haswell.Test");
        let desktop = root.join("Desktop");
        let executable = desktop.join("Haswell.Test.exe");
        fs::create_dir_all(&desktop).unwrap();
        fs::write(&executable, b"exe").unwrap();

        let store_home = store.join("updates").join("jre-27.0.1.1-winX64");
        let store_java = crate::runner::java_executable_file(&store_home);
        fs::create_dir_all(store_java.parent().unwrap()).unwrap();
        fs::write(&store_java, b"java").unwrap();
        assert_eq!(find_existing_java_at(&store, Some(&executable), true), Some(store_home.clone()));

        fs::remove_dir_all(store.join("updates")).unwrap();
        let executable_home = desktop.join("updates").join("jre-27.0.1.1-winX64");
        let executable_java = crate::runner::java_executable_file(&executable_home);
        fs::create_dir_all(executable_java.parent().unwrap()).unwrap();
        fs::write(&executable_java, b"java").unwrap();
        assert_eq!(find_existing_java_at(&store, Some(&executable), true), Some(executable_home));
        assert_eq!(find_existing_java_at(&store, Some(&executable), false), None);

        fs::remove_dir_all(desktop.join("updates")).unwrap();
        assert_eq!(find_existing_java_at(&store, Some(&executable), true), None);
        fs::remove_dir_all(root).unwrap();
    }

    /// The Windows system folder stands in for `C:\Games\Haswell.Test`.
    /// `C:\Games\Haswell.Test\updates\jre-27.0.1.1-winX64\bin\javaw.exe` → the Java folder and the launcher folder.
    #[cfg(windows)]
    #[test]
    fn takes_the_folders_of_a_running_javaw() {
        assert_eq!(
            folders_of_the_running_java(Path::new(r"C:\Games\Haswell.Test\updates\jre-27.0.1.1-winX64\bin\javaw.exe")),
            Some((
                PathBuf::from(r"C:\Games\Haswell.Test\updates\jre-27.0.1.1-winX64\bin"),
                PathBuf::from(r"C:\Games\Haswell.Test")
            ))
        );
    }

    #[cfg(windows)]
    #[test]
    fn finds_java_next_to_the_running_javaw() {
        let system = std::env::temp_dir().join(format!("prestarter-test-system-{}", std::process::id()));
        let _ = fs::remove_dir_all(&system);
        let bin = system.join("updates").join("jre-27.0.1.1-winX64").join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("java.exe"), b"").unwrap();
        fs::write(bin.join("javaw.exe"), b"").unwrap();
        assert!(find_java_in(&system).is_some_and(|home| home.ends_with(format!("jre-27.0.1.1-{}", crate::config::java_dir_suffix()))));
        // Java installed by this prestarter is not the Java of the launcher.
        let running = folders_of_the_running_java(&bin.join("javaw.exe")).unwrap();
        assert!(find_java_beside(running.0.clone(), running.1.clone(), &system).is_none());
        assert!(find_java_beside(running.0, running.1, &std::env::temp_dir()).is_some());
        let _ = fs::remove_dir_all(&system);
    }
}
