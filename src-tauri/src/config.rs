#[cfg(not(windows))]
use anyhow::anyhow;
use anyhow::Result;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tested {
    use std::{path::PathBuf, sync::Mutex};

    /// Folders and addresses of a test scene instead of the real ones.
    pub static STORE: Mutex<Option<PathBuf>> = Mutex::new(None);
    pub static SYSTEM: Mutex<Option<PathBuf>> = Mutex::new(None);
    pub static URLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// The thread that plays a scene: only it sees the pretend folders.
    pub static THREAD: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);
}

#[cfg(test)]
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
static SCENE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Without a scene the tests use their own folders too, never the real ones of this computer.
#[cfg(test)]
pub fn in_pretend_or_alone() -> bool {
    !SCENE.load(std::sync::atomic::Ordering::SeqCst) || in_pretend()
}

#[cfg(test)]
pub fn in_pretend() -> bool {
    *tested::THREAD.lock().unwrap() == Some(std::thread::current().id())
}

/// Folders and addresses of a test scene instead of the real ones.
/// No two scenes at a time: the other tests wait for the lock the scene holds.
#[cfg(test)]
pub fn pretend(store: &Path, system: &Path) -> std::sync::MutexGuard<'static, ()> {
    let scene = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    *tested::THREAD.lock().unwrap() = Some(std::thread::current().id());
    *tested::STORE.lock().unwrap() = Some(store.to_path_buf());
    *tested::SYSTEM.lock().unwrap() = Some(system.to_path_buf());
    SCENE.swap(true, std::sync::atomic::Ordering::SeqCst);
    scene
}

/// The thread that plays the scene: only it sees the pretend folders. A start in another
/// thread ends where it would have to go on, so that it can never wait for ever in a test,
/// and can never start anything for real.
#[cfg(test)]
pub fn same_thread() -> bool {
    *tested::THREAD.lock().unwrap() == Some(std::thread::current().id())
}

/// A test without a scene works on folders of its own and must not start anything that
/// would look like a launcher to another test: the start simply does not happen.
#[cfg(test)]
pub fn pretend_no_launcher() -> std::sync::MutexGuard<'static, ()> {
    let scene = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    *tested::THREAD.lock().unwrap() = Some(std::thread::current().id());
    *tested::STORE.lock().unwrap() = None;
    *tested::SYSTEM.lock().unwrap() = None;
    *tested::URLS.lock().unwrap() = Vec::new();
    SCENE.swap(false, std::sync::atomic::Ordering::SeqCst);
    std::env::remove_var("PRETEND_SPAWN_FAILS");
    std::env::remove_var("PRETEND_STARTS_FOR_EVER");
    scene
}

/// Whether the test in this thread uses the pretend server. The tests of the download itself
/// do not: they talk to a real server on this computer.
#[cfg(test)]
pub fn pretend_server() -> bool {
    in_pretend_or_alone() && std::env::var_os("PRETEND_REAL_SERVER").is_none()
}

/// Another launcher installed on this computer, in the same scene.
#[cfg(test)]
pub fn pretend_system(system: &Path) {
    *tested::SYSTEM.lock().unwrap() = Some(system.to_path_buf());
}

#[cfg(test)]
pub fn pretend_urls(urls: &[&str]) {
    *tested::URLS.lock().unwrap() = urls.iter().map(|url| url.to_string()).collect();
}

#[cfg(test)]
pub fn pretend_end() {
    let this = Some(std::thread::current().id());
    let mut thread = tested::THREAD.lock().unwrap();
    if *thread == this {
        *thread = None;
        *tested::STORE.lock().unwrap() = None;
        *tested::SYSTEM.lock().unwrap() = None;
        *tested::URLS.lock().unwrap() = Vec::new();
        SCENE.swap(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The launcher could not be started, either with any Java or only with the Java of the launcher.
#[cfg(test)]
pub fn refuse_starting(java_of_the_launcher: Option<&Path>) {
    std::env::set_var("PRETEND_SPAWN_FAILS", java_of_the_launcher.map(|_| "launcher").unwrap_or("1"));
}

/// The only Java version this prestarter installs.
pub const JAVA_FEATURE_VERSION: u32 = 27;

/// Folders with `<platform>.json` manifests and Java archives, the main server first (set at build time).
pub fn java_urls() -> Vec<&'static str> {
    #[cfg(test)]
    return tested::URLS.lock().unwrap().iter().filter(|_| in_pretend_or_alone()).map(|url| &*Box::leak(url.clone().into_boxed_str())).collect();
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

/// On Windows the launcher keeps its files in `C:\Games\<project>`, and Java lives there too.
#[cfg(windows)]
pub fn store_dir() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(store) = tested::STORE.lock().unwrap().clone().filter(|_| in_pretend_or_alone()) {
        return Ok(store);
    }
    Ok(PathBuf::from(r"C:\Games\Haswell.Test"))
}

/// In the checks: the `bin` folder of the `javaw.exe` that runs the prestarter, and the folder of its Java.
#[cfg(all(test, windows))]
pub fn system_dir_of_the_launcher() -> Option<PathBuf> {
    let launcher = tested::SYSTEM.lock().unwrap().clone()?;
    let java = crate::system::find_java_in(&launcher)?;
    Some(java.join("bin"))
}

#[cfg(not(windows))]
pub fn store_dir() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(store) = tested::STORE.lock().unwrap().clone().filter(|_| in_pretend_or_alone()) {
        return Ok(store);
    }
    let data = dirs_next::data_dir().ok_or_else(|| anyhow!("Cannot find AppData directory"))?;
    Ok(data.join("GravitLauncherStore"))
}
