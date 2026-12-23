use anyhow::{bail, Context, Result};
use std::{
    env,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};
use zip::read::ZipArchive;

/// Output of the launcher, kept for diagnosing failed starts.
pub const LOG_FILE: &str = "prestarter-launcher.log";

/// How long to watch the launcher for an immediate crash.
const START_WATCH: Duration = Duration::from_secs(6);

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

/// Report a launcher that stops right after the start. One that keeps running is left alone.
pub fn watch_start(mut child: Child, log: &Path) -> Result<()> {
    let started = Instant::now();
    while started.elapsed() < START_WATCH {
        if let Some(status) = child.try_wait()? {
            let output = String::from_utf8_lossy(&fs::read(log).unwrap_or_default()).into_owned();
            // The launcher may exit successfully after starting a second process, or after logging an error.
            if !status.success() || output.contains(" ERROR ") {
                bail!(
                    "Launcher stopped ({status}). {}\nLog: {}",
                    summarize(&output),
                    log.display()
                );
            }
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// The most telling line of the log, short enough for the window.
fn summarize(output: &str) -> String {
    let lines: Vec<_> = output.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let line = lines
        .iter()
        .find(|l| l.contains("Exception") || l.contains("Error") || l.contains(" ERROR "))
        .or(lines.last())
        .copied()
        .unwrap_or("The log is empty");
    line.chars().take(220).collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn watch(script: &str, name: &str) -> Result<()> {
        let log = env::temp_dir().join(format!("prestarter-test-{name}-{}.log", std::process::id()));
        let child = Command::new("sh")
            .args(["-c", script])
            .stdout(File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let result = watch_start(child, &log);
        let _ = fs::remove_file(log);
        result
    }

    #[test]
    fn reports_a_launcher_that_crashes() {
        let error = watch("echo 'Error: boom'; exit 1", "crash").unwrap_err().to_string();
        assert!(error.contains("Error: boom"));
        assert!(watch("echo '12:00 ERROR failed'", "logged").is_err());
        assert!(watch("echo ok", "ok").is_ok());
    }
}
