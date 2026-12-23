#[cfg(not(windows))]
use anyhow::anyhow;
use anyhow::Result;
use std::path::PathBuf;

/// The only Java version this prestarter installs.
pub const JAVA_FEATURE_VERSION: u32 = 27;

/// Folder on our server with `<platform>.json` manifests and Java archives (set at build time).
pub const JAVA_URL: &str = env!("PRESTARTER_JAVA_URL");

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
    Ok(PathBuf::from(r"C:\Games\Haswell.Tech"))
}

#[cfg(not(windows))]
pub fn store_dir() -> Result<PathBuf> {
    let data = dirs_next::data_dir().ok_or_else(|| anyhow!("Cannot find AppData directory"))?;
    Ok(data.join("GravitLauncherStore"))
}
