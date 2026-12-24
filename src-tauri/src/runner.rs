use anyhow::{bail, Context, Result};
use std::{
    env,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Child, Command},
};
use zip::read::ZipArchive;

/// Output of the launcher, kept for diagnosing failed starts.
pub const LOG_FILE: &str = "prestarter-launcher.log";

pub fn java_executable_file(java_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        java_dir.join("bin/javaw.exe")
    } else {
        java_dir.join("bin/java")
    }
}

/// LaunchServer appends the launcher JAR to the prestarter. The file from a release has none.
pub fn check_launcher_attached() -> Result<()> {
    let attached = File::open(env::current_exe()?)
        .ok()
        .and_then(|file| ZipArchive::new(file).ok())
        .is_some_and(|zip| zip.index_for_name("META-INF/MANIFEST.MF").is_some());
    if !attached {
        bail!("No launcher inside this file. Use the .exe that LaunchServer builds with the Prestarter module");
    }
    Ok(())
}

/// Start the launcher from this file with the installed Java.
/// The caller must exit right away: a launcher update overwrites this file,
/// which Windows forbids while the prestarter is running.
pub fn spawn_launcher(java_dir: &Path, log: &Path) -> Result<Child> {
    let java_exe = java_executable_file(java_dir);

    let current_exe = env::current_exe()?;
    let args: Vec<_> = env::args_os().skip(1).collect();

    let mut command = Command::new(&java_exe);
    command
        .arg("-Dlauncher.noJavaCheck=true")
        .arg("-jar")
        .arg(current_exe)
        .args(args);
    // The log of the previous start may explain a crash: keep it.
    if fs::metadata(log).is_ok_and(|m| m.len() > 0) {
        let _ = fs::rename(log, log.with_extension("previous.log"));
    }
    // A log that cannot be written must not stop the launch.
    if let Ok(output) = File::create(log) {
        if let Ok(errors) = output.try_clone() {
            command.stdout(output).stderr(errors);
        }
    }
    command
        .spawn()
        .with_context(|| format!("Cannot start {}", java_exe.display()))
}
