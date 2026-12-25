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
}

/// Folders and addresses of a test scene instead of the real ones.
#[cfg(test)]
pub fn pretend(store: &Path, system: &Path) {
    *tested::STORE.lock().unwrap() = Some(store.to_path_buf());
    *tested::SYSTEM.lock().unwrap() = Some(system.to_path_buf());
}

#[cfg(test)]
pub fn pretend_end() {
    *tested::STORE.lock().unwrap() = None;
    *tested::SYSTEM.lock().unwrap() = None;
}

/// The only Java version this prestarter installs.
pub const JAVA_FEATURE_VERSION: u32 = 27;

/// Folders with `<platform>.json` manifests and Java archives, the main server first (set at build time).
pub fn java_urls() -> Vec<&'static str> {
    #[cfg(test)]
    return tested::URLS.lock().unwrap().iter().map(|url| &*Box::leak(url.clone().into_boxed_str())).collect();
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
    if let Some(store) = tested::STORE.lock().unwrap().clone() {
        return Ok(store);
    }
    Ok(PathBuf::from(r"C:\Games\Haswell.Test"))
}

/// Windows system folder, where the `javaw.exe` of an installed launcher normally is.
#[cfg(windows)]
pub fn system_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(system) = tested::SYSTEM.lock().unwrap().clone() {
        return system;
    }
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    PathBuf::from(system).join("System32")
}

#[cfg(not(windows))]
pub fn store_dir() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(store) = tested::STORE.lock().unwrap().clone() {
        return Ok(store);
    }
    let data = dirs_next::data_dir().ok_or_else(|| anyhow!("Cannot find AppData directory"))?;
    Ok(data.join("GravitLauncherStore"))
}
