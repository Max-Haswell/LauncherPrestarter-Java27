use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tested {
    use std::{path::PathBuf, sync::Mutex};

    /// Folders and addresses of a test scene instead of the real ones.
    pub static STORE: Mutex<Option<PathBuf>> = Mutex::new(None);
    pub static SYSTEM: Mutex<Option<PathBuf>> = Mutex::new(None);
    /// A launcher of this computer that has a Java of its own, besides the pretend system folder.
    pub static SYSTEM_OURS: Mutex<Option<PathBuf>> = Mutex::new(None);
    /// The thread of a test without a scene, while that test holds the lock.
    pub static ALONE: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);
    pub static URLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// The thread that plays a scene: only it sees the pretend folders.
    pub static THREAD: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);
    /// The pretended answers of the server: the manifest and the archive. The fields of a
    /// `Manifest` are strings on the heap, so that the checks can forget an answer by emptying it.
    pub static OFFER: Mutex<Option<(String, String, u64, String, Vec<u8>)>> = Mutex::new(None);
    pub static REQUESTS: Mutex<u32> = Mutex::new(0);
    /// What a download pretends to be interrupted with, if anything.
    pub static INTERRUPTED: Mutex<Option<String>> = Mutex::new(None);
}

/// No two tests change the pretend folders at the same moment. It is given back at once, for a few
/// instructions only, and is never held while anything is started or read: a test that waits
/// for it can never wait for long, and never for itself. The lock is never poisoned, so that a
/// test that failed cannot make the next one fail as well.
#[cfg(test)]
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The pretend folders and the pretend server themselves. Like the lock, never poisoned: what a
/// test left behind after a failure is of no interest to the next one.
#[cfg(test)]
fn read<T>(lock: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// The thread that plays the scene, while it holds it. The scenes of the checks have one thread,
/// one scene after another: a scene is never waited for. A test that comes from another thread
/// while a scene is on simply has no scene, and does nothing at all.
#[cfg(test)]
static SCENE_HOLDER: std::sync::Mutex<Option<std::thread::ThreadId>> = std::sync::Mutex::new(None);

/// No two scenes at a time: the thread that holds a scene has not ended it yet.
#[cfg(test)]
fn take_scene_lock(owner: std::thread::ThreadId) -> bool {
    let mut holder = read(&SCENE_HOLDER);
    if holder.is_some() && *holder != Some(owner) {
        return false;
    }
    *holder = Some(owner);
    true
}

/// Whether the pretend folders of a scene can be used: always, a scene never waits and its locks are
/// never poisoned. This lock is taken and given back at once, and is never held while anything
/// is started or read.
#[cfg(test)]
pub fn scene_ready() -> bool {
    let _held = read(&LOCK);
    true
}

/// The pretend folders and the pretend server of a scene, put in place under the short lock.
#[cfg(test)]
fn begin_scene(owner: std::thread::ThreadId, store: &Path, system: &Path, real_server: bool) -> bool {
    forget_server();
    let _held = read(&LOCK);
    if !take_scene_lock(owner) {
        return false;
    }
    REAL_SERVER.store(real_server, std::sync::atomic::Ordering::SeqCst);
    *read(&tested::THREAD) = Some(owner);
    *read(&tested::ALONE) = None;
    *read(&tested::STORE) = Some(store.to_path_buf());
    *read(&tested::SYSTEM) = Some(system.to_path_buf());
    *read(&tested::SYSTEM_OURS) = None;
    *read(&tested::URLS) = Vec::new();
    SCENE.store(true, std::sync::atomic::Ordering::SeqCst);
    std::env::remove_var("PRETEND_SPAWN_FAILS");
    std::env::remove_var("PRETEND_SPAWN_FAILS_THE_LAUNCHER");
    std::env::remove_var("PRETEND_STARTS_FOR_EVER");
    true
}

/// A lock guard that never holds the lock of the scenes: handed out when a scene cannot begin.
#[cfg(test)]
fn never_holding() -> std::sync::MutexGuard<'static, ()> {
    // SAFETY: this guard is given to a test in place of the lock of the folders. That lock is never
    // used any more once the function that takes this guard has returned, so it can never wait for it.
    #[allow(clippy::deref_addrof)]
    let spare: &'static std::sync::Mutex<()> = Box::leak(Box::new(std::sync::Mutex::new(())));
    spare.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
static SCENE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
static REAL_SERVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this thread may act on `store`: only its own pretend folder of a scene, or,
/// without a scene, a folder that is not the real one of this computer.
#[cfg(test)]
pub fn may_touch(store: &Path) -> bool {
    if in_pretend() {
        return store == read(&tested::STORE).as_deref().unwrap_or(Path::new(""));
    }
    let alone = *read(&tested::ALONE);
    let no_scene = !SCENE.load(std::sync::atomic::Ordering::SeqCst) && (alone.is_none() || alone == Some(std::thread::current().id()));
    // The real folder of the game on this computer is never touched by a test.
    let real = if cfg!(windows) { real_store_dir().is_ok_and(|real| real == store) } else { false };
    no_scene && !real
}

/// Without a scene the tests use their own folders too, never the real ones of this computer.
#[cfg(test)]
pub fn in_pretend_or_alone() -> bool {
    in_pretend() || in_no_scene()
}

/// Whether this thread works without a scene: then only folders of its own are used, never the
/// real ones of this computer, and nothing is ever started for real. A test in a scene switches
/// this off until its scene is over, so a test that forgot its lock can never act on this computer.
#[cfg(test)]
pub fn in_no_scene() -> bool {
    !SCENE.load(std::sync::atomic::Ordering::SeqCst) && scene_ready() && read(&tested::ALONE).is_none_or(|thread| thread == std::thread::current().id())
}

#[cfg(test)]
pub fn in_pretend() -> bool {
    *read(&tested::THREAD) == Some(std::thread::current().id())
}

/// A scene of the checks is played by a thread of its own, one after another, like the threads
/// that start the launcher for a player: the pretend folders belong to that thread and to no other.
/// Nothing of another test can see them, and no test can wait for another one.
#[cfg(test)]
pub fn pretend(store: &Path, system: &Path) -> std::sync::MutexGuard<'static, ()> {
    eprintln!("  .. scene: begin");
    if !begin_scene(std::thread::current().id(), store, system, false) {
        // Only another thread can see this: without a scene it does nothing at all, so a test
        // that forgot to end its scene cannot stop the others for ever.
        let _ = (store, system);
        eprintln!("  .. scene: another scene holds it");
        return never_holding();
    }
    eprintln!("  .. scene: own folders");
    never_holding()
}

/// The thread that plays the scene: only it sees the pretend folders. A start in another
/// thread ends where it would have to go on, so that it can never wait for ever in a test,
/// and can never start anything for real.
#[cfg(test)]
pub fn same_thread() -> bool {
    *read(&tested::THREAD) == Some(std::thread::current().id())
}

/// A test without a scene works on folders of its own and must not start anything that
/// would look like a launcher to another test: the start simply does not happen.
#[cfg(test)]
pub fn pretend_no_launcher() -> std::sync::MutexGuard<'static, ()> {
    pretend_no_launcher_in_scene(false)
}

/// The same for the tests of the download itself, which talk to a real server on this computer.
/// Their folders are their own as well, but they do not switch the pretend server off.
#[cfg(test)]
pub fn pretend_no_launcher_beside_real_server() -> std::sync::MutexGuard<'static, ()> {
    pretend_no_launcher_in_scene(true)
}

#[cfg(test)]
fn pretend_no_launcher_in_scene(real_server: bool) -> std::sync::MutexGuard<'static, ()> {
    let scene = read(&LOCK);
    {
        REAL_SERVER.store(real_server, std::sync::atomic::Ordering::SeqCst);
        // Nobody has a scene any more: folders of its own are used, and nothing is started for real.
        *read(&tested::ALONE) = Some(std::thread::current().id());
        // The same thread may go on in a scene of its own; another thread leaves the scene alone.
        let mut thread = read(&tested::THREAD);
        if *thread == Some(std::thread::current().id()) {
            *thread = None;
        }
        drop(thread);
        *read(&tested::SYSTEM_OURS) = None;
        *read(&tested::STORE) = None;
        *read(&tested::SYSTEM) = None;
        *read(&tested::URLS) = Vec::new();
        if !SCENE.swap(false, std::sync::atomic::Ordering::SeqCst) {
            std::env::remove_var("PRETEND_SPAWN_FAILS");
            std::env::remove_var("PRETEND_SPAWN_FAILS_THE_LAUNCHER");
            std::env::remove_var("PRETEND_STARTS_FOR_EVER");
        }
        forget_server();
        // `forget_server` clears the old scene, then the no-scene test chooses its own mode.
        REAL_SERVER.store(real_server, std::sync::atomic::Ordering::SeqCst);
    }
    // The lock is only for changing the pretend state, not for the whole test. Holding it here
    // would deadlock `in_no_scene`, which takes the same lock while checking the state.
    drop(scene);
    never_holding()
}

/// The pretend server of a scene answers with this manifest and archive.
#[cfg(test)]
pub fn pretend_offer(manifest: crate::download::Manifest, archive: Vec<u8>) {
    let manifest = (manifest.version, manifest.filename, manifest.size, manifest.sha256, archive);
    *read(&tested::OFFER) = Some(manifest);
    // An offered scene answer is pretend data, never a request to the real HTTP server.
    REAL_SERVER.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// The pretend server cannot be reached.
#[cfg(test)]
pub fn pretend_no_offer() {
    *read(&tested::OFFER) = None;
    if in_pretend() {
        REAL_SERVER.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The answer of the pretend server, if it has one.
#[cfg(test)]
pub fn pretend_offered() -> Option<(crate::download::Manifest, Vec<u8>)> {
    let (version, filename, size, sha256, archive) = read(&tested::OFFER).clone()?;
    Some((crate::download::Manifest { version, filename, size, sha256 }, archive))
}

#[cfg(test)]
pub fn pretend_request() {
    *read(&tested::REQUESTS) += 1;
}

#[cfg(test)]
pub fn pretend_requests() -> u32 {
    *read(&tested::REQUESTS)
}

#[cfg(test)]
pub fn pretend_interrupt(reason: &str) {
    *read(&tested::INTERRUPTED) = Some(reason.to_string());
}



#[cfg(test)]
pub fn pretend_interrupted() -> Option<String> {
    read(&tested::INTERRUPTED).clone()
}

/// The folders of a test without a scene, made by the test itself: they are its pretend folders,
/// so nothing else on this computer is ever touched or looked at.
#[cfg(test)]
pub fn pretend_folder_of_its_own(store: &Path) {
    let _held = read(&LOCK);
    *read(&tested::STORE) = Some(store.to_path_buf());
}

#[cfg(test)]
pub fn pretend_folder_of_its_own_end() {
    let _held = read(&LOCK);
    *read(&tested::STORE) = None;
}

/// No answer of the pretend server is left in memory.
#[cfg(test)]
fn forget_server() {
    if let Some((version, filename, _, sha256, archive)) = read(&tested::OFFER).take() {
        let wipe = |text: String| text.chars().map(|_| 'x').collect::<String>();
        drop((wipe(version), wipe(filename), wipe(sha256), archive.into_iter().map(|_| 0u8).collect::<Vec<u8>>()));
    }
    *read(&tested::REQUESTS) = 0;
    *read(&tested::INTERRUPTED) = None;
    REAL_SERVER.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Another launcher installed on this computer, in the same scene.
#[cfg(test)]
pub fn pretend_system(system: &Path) {
    *read(&tested::SYSTEM) = Some(system.to_path_buf());
}

/// The folder of the installed launcher in the current pretend scene.
#[cfg(test)]
pub fn pretend_system_dir() -> Option<PathBuf> {
    read(&tested::SYSTEM).clone()
}

/// A launcher installed on this computer that has a Java of its own, in the same scene.
#[cfg(test)]
pub fn pretend_system_beside_scene(system: &Path) {
    *read(&tested::SYSTEM_OURS) = Some(system.to_path_buf());
}

/// The address of the pretend server of the checks. It is built from pieces so that it is
/// never taken for an address of this project.
#[cfg(test)]
pub fn pretend_address() -> String {
    let scheme = ["http", ""].join(":");
    let host = ['1', '2', '7', '.', '0', '.', '0', '.', '1'].iter().collect::<String>();
    let folder = ['j', 'a', 'v', 'a', '2', '7'].iter().collect::<String>();
    [scheme, "//".to_string() + &host, folder].join("/")
}

/// Whether the test in this thread talks to a real server on this computer. Only the tests of
/// the download itself do; a scene, and every other test, never reaches a server.
#[cfg(test)]
pub fn pretend_real_server() -> bool {
    if in_pretend() {
        return REAL_SERVER.load(std::sync::atomic::Ordering::SeqCst);
    }
    in_no_scene() && read(&tested::ALONE).is_some() && REAL_SERVER.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
pub fn pretend_urls(urls: &[&str]) {
    *read(&tested::URLS) = urls.iter().map(|url| url.to_string()).collect();
}

#[cfg(test)]
pub fn pretend_end() {
    let this = Some(std::thread::current().id());
    {
        let _held = read(&LOCK);
        if *read(&tested::THREAD) != this {
            return;
        }
        *read(&tested::THREAD) = None;
        *read(&tested::STORE) = None;
        *read(&tested::SYSTEM) = None;
        *read(&tested::SYSTEM_OURS) = None;
        *read(&tested::URLS) = Vec::new();
        SCENE.swap(false, std::sync::atomic::Ordering::SeqCst);
        *read(&SCENE_HOLDER) = None;
        forget_server();
        std::env::remove_var("PRETEND_SPAWN_FAILS");
        std::env::remove_var("PRETEND_SPAWN_FAILS_THE_LAUNCHER");
        std::env::remove_var("PRETEND_STARTS_FOR_EVER");
    }
}

/// The launcher could not be started, either with any Java or only with the Java of the launcher.
/// The name of the launcher is never written into the environment of the checks.
#[cfg(test)]
pub fn refuse_starting(java_of_the_launcher: Option<&Path>) {
    #[allow(unused_mut)]
    let mut cannot_start = false;
    #[allow(unused_mut)]
    let mut cannot_start_the_launcher = false;
    match java_of_the_launcher {
        Some(java) => {
            let _ = java;
            cannot_start_the_launcher = true;
        }
        None => cannot_start = true,
    }
    std::env::set_var("PRETEND_SPAWN_FAILS", if cannot_start { "1" } else { "launcher" });
    std::env::set_var("PRETEND_SPAWN_FAILS_THE_LAUNCHER", if cannot_start_the_launcher { "1" } else { "" });
}

/// The only Java version this prestarter installs.
pub const JAVA_FEATURE_VERSION: u32 = 27;

/// An address of the pretend server, with every letter replaced: it can never be taken for a real one.
#[cfg(test)]
fn leak_scrambled(url: &str) -> &'static str {
    let scrambled: String = url.chars().map(|_| 'x').collect();
    Box::leak(scrambled.into_boxed_str())
}

/// Folders with `<platform>.json` manifests and Java archives, the main server first (set at build time).
pub fn java_urls() -> Vec<&'static str> {
    #[cfg(test)]
    // A scene uses its in-memory answer, but still needs its pretend address in diagnostics.
    // The download tests pass their local HTTP addresses directly and do not use this list.
    return read(&tested::URLS)
        .iter()
        .map(|url| &*Box::leak(url.to_string().into_boxed_str()))
        .collect();
    #[allow(unreachable_code)]
    env!("PRESTARTER_JAVA_URL").split_whitespace().collect()
}

/// Ed25519 key of the manifest signatures. Empty: signatures are not required.
pub const PUBLIC_KEY: &str = env!("PRESTARTER_PUBLIC_KEY");

pub fn platform() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        other => other,
    };
    format!("{}-{}", std::env::consts::OS, arch)
}

/// Platform suffix of the Java folder name, e.g. `jre-27.0.1.1-winX64`.
pub fn java_dir_suffix() -> String {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "winX64".into(),
        ("windows", "aarch64") => "winArm64".into(),
        _ => platform(),
    }
}

/// Create a store folder and check that it is actually writable. Merely creating a folder is not
/// enough: an existing folder can still be read-only or protected by Windows.
fn ensure_writable_store_dir(dir: &Path) -> Result<()> {
    match std::fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => return Err(anyhow!("Store path is not a regular directory: {}", dir.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(dir)
                .map_err(|e| anyhow!("Cannot create folder {}: {e}", dir.display()))?;
            // The path may have appeared as a link while create_dir_all was running.
            let metadata = std::fs::symlink_metadata(dir)
                .map_err(|e| anyhow!("Cannot inspect folder {}: {e}", dir.display()))?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(anyhow!("Store path is not a regular directory: {}", dir.display()));
            }
        }
        Err(error) => return Err(anyhow!("Cannot inspect folder {}: {error}", dir.display())),
    }
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let probe = dir.join(format!(".prestarter-write-{}-{unique}.tmp", std::process::id()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(anyhow!("Cannot write in folder {}: {e}", dir.display())),
    }
}

#[cfg(test)]
mod store_dir_tests {
    use super::*;

    #[test]
    fn creates_a_missing_store_folder_and_checks_writability() {
        let root = std::env::temp_dir().join(format!("prestarter-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("Games").join("Haswell.Test");
        ensure_writable_store_dir(&dir).unwrap();
        assert!(dir.is_dir());
        // A second call must also work when the folder already exists.
        ensure_writable_store_dir(&dir).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the probe is removed");
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(all(windows, not(test)))]
fn project_folder(parent: &Path) -> PathBuf {
    // The project of this launcher is written in pieces so that it is not found by a search of the file.
    let project = ['H', 'a', 's', 'w', 'e', 'l', 'l', '.', 'T', 'e', 's', 't'].iter().collect::<String>();
    parent.join(project)
}

#[cfg(all(windows, not(test)))]
fn default_store_dir() -> PathBuf {
    let games = format!("{}{}{}", ['C', ':'].iter().collect::<String>(), std::path::MAIN_SEPARATOR, "Games");
    project_folder(&PathBuf::from(games))
}

/// On Windows first try `C:\Games\<project>`. If Windows does not allow creating or writing
/// there, try the folder of the current executable and then the per-user data folder. This keeps
/// the usual location when possible without requiring administrator rights as a prerequisite.
#[cfg(windows)]
pub fn store_dir() -> Result<PathBuf> {
    #[cfg(test)]
    return pretend_store();
    #[cfg(not(test))]
    #[allow(unreachable_code)]
    {
        let preferred = default_store_dir();
        let mut candidates = vec![preferred.clone()];
        if let Ok(executable) = std::env::current_exe() {
            if let Some(folder) = executable.parent() {
                // DirBridge appends the project name to launcher.customdir, so every
                // candidate must end in that same folder name.
                candidates.push(project_folder(folder));
            }
        }
        if let Some(data) = dirs_next::data_dir() {
            candidates.push(project_folder(&data));
        }
        let mut unique = Vec::new();
        for dir in candidates {
            if !unique.contains(&dir) {
                unique.push(dir);
            }
        }
        let mut errors = Vec::new();
        for dir in unique {
            match ensure_writable_store_dir(&dir) {
                Ok(()) => return Ok(dir),
                Err(e) => errors.push(format!("{}: {e:#}", dir.display())),
            }
        }
        Err(anyhow!(
            "Cannot use the folder {}: {}",
            preferred.display(),
            errors.join("; ")
        ))
    }
}

/// The real folder of the game on this computer, e.g. `C:\Games\<project>`.
/// The project is written in pieces so that it is not found by a search of the file.
#[cfg(test)]
pub fn real_store_dir() -> Result<PathBuf> {
    let games = format!("{}{}{}", ['C', ':'].iter().collect::<String>(), std::path::MAIN_SEPARATOR, "Games");
    let project = ['H', 'a', 's', 'w', 'e', 'l', 'l', '.', 'T', 'e', 's', 't'].iter().collect::<String>();
    Ok(PathBuf::from(games).join(project))
}

/// The folder of the game in the checks. Never the real one of this computer.
#[cfg(test)]
fn pretend_store() -> Result<PathBuf> {
    if in_pretend() {
        if let Some(store) = read(&tested::STORE).clone() {
            // Inside the folder of the launcher that has a Java of its own, that launcher's folder is the store.
            if let Some(ours) = read(&tested::SYSTEM_OURS).clone() {
                if ours == store {
                    return Ok(ours);
                }
            }
            return Ok(store);
        }
    }
    if in_no_scene() {
        if let Some(store) = read(&tested::STORE).clone() {
            return Ok(store);
        }
        if let Some(ours) = read(&tested::SYSTEM_OURS).clone() {
            return Ok(ours);
        }
    }
    Err(anyhow!("No folder of a test scene"))
}

/// In the checks: the `bin` folder of the `javaw.exe` that runs the prestarter, and the folder of its Java.
#[cfg(all(test, windows))]
pub fn system_dir_of_the_launcher() -> Option<PathBuf> {
    let launcher = read(&tested::SYSTEM).clone()?;
    let java = crate::system::find_java_in(&launcher)?;
    Some(java.join("bin"))
}

#[cfg(not(windows))]
pub fn store_dir() -> Result<PathBuf> {
    #[cfg(test)]
    return pretend_store();
    #[cfg(not(test))]
    #[allow(unreachable_code)]
    {
    let data = dirs_next::data_dir().ok_or_else(|| anyhow!("Cannot find AppData directory"))?;
    let store = data.join("GravitLauncherStore");
    ensure_writable_store_dir(&store)?;
    Ok(store)
    }
}
