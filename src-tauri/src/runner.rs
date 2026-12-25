use anyhow::{bail, Context, Result};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Child, Command},
};
use zip::read::ZipArchive;

/// The started launcher, if there is one: in the checks nothing is started.
#[cfg(not(test))]
pub type Started = Child;
#[cfg(test)]
pub type Started = Option<Child>;

/// Output of the launcher, kept for diagnosing failed starts.
pub const LOG_FILE: &str = "prestarter-launcher.log";
/// A copy of this file that the launcher runs from, e.g. `prestarter-own-HaswellTest.exe`.
pub const OWN_COPY: &str = "prestarter-own-";

/// Java of this computer that is not ours: its launcher is installed and has Java 27.
pub struct LauncherJava {
    pub java_home: PathBuf,
    pub launcher_dir: PathBuf,
}

pub fn java_executable_file(java_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        java_dir.join("bin/javaw.exe")
    } else {
        java_dir.join("bin/java")
    }
}

/// LaunchServer appends the launcher JAR to the prestarter. The file from a release has none.
pub fn check_launcher_attached() -> Result<()> {
    #[cfg(test)]
    if !crate::config::same_thread() {
        return Err(anyhow::anyhow!("No launcher inside this file"));
    }
    let attached = File::open(env::current_exe()?)
        .ok()
        .and_then(|file| ZipArchive::new(file).ok())
        .is_some_and(|zip| zip.index_for_name("META-INF/MANIFEST.MF").is_some());
    if !attached {
        bail!("No launcher inside this file. Use the .exe that LaunchServer builds with the Prestarter module");
    }
    Ok(())
}

/// Start the launcher from this file with the installed Java, or with the Java of the
/// installed launcher itself, if there is one.
/// The caller must exit right away: a launcher update overwrites this file,
/// which Windows forbids while the prestarter is running.
/// The launcher keeps running the Java it was started with, so on Windows that Java gets a copy
/// of its `bin` folder: otherwise the Java here could never be replaced.
pub fn spawn_launcher(java_dir: &Path, system: Option<&LauncherJava>, log: &Path) -> Result<Started> {
    // In the checks the Java is only a folder name: nothing is started with it.
    #[cfg(test)]
    {
        let current_exe = env::current_exe()?;
        let args: Vec<_> = env::args_os().skip(1).collect();
        let copy = system.and_then(|system| copy_of_this_file(&system.launcher_dir));
        // The command names the Java of the launcher, if it is the one.
        let (java_exe, _) = launcher_java(java_dir, system.filter(|_| copy.is_none()))?;
        let launcher_file = copy.clone().unwrap_or(current_exe);
        let started = start_launcher(&java_exe, &launcher_file, &args, log);
        if started.is_err() {
            if let Some(copy) = &copy {
                let _ = fs::remove_file(copy);
            }
        }
        started?;
        // The launcher is never started for real here: a process that would end at once.
        std::thread::spawn(|| Command::new(std::env::current_exe()?).status());
        return Ok(None);
    }
    #[cfg(not(test))]
    {
        let (java_exe, folder) = launcher_java(java_dir, system)?;
        let current_exe = env::current_exe()?;
        let args: Vec<_> = env::args_os().skip(1).collect();

        // This file cannot be updated while the launcher runs from it, so the launcher runs from
        // a copy, and this file stays free for its update.
        let copy = system.and_then(|system| copy_of_this_file(&system.launcher_dir));
        let launcher_file = copy.clone().unwrap_or(current_exe);

        // The log of the previous start may explain a crash: keep it.
        if fs::metadata(log).is_ok_and(|m| m.len() > 0) {
            let _ = fs::rename(log, log.with_extension("previous.log"));
        }

        let started = start_launcher(&java_exe, &launcher_file, &args, log);
        let started = started.map_err(|e| e.context(format!("Cannot start {}", java_exe.display())));
        if started.is_err() {
            // The launcher needs neither a Java nor a launcher file it could not be started with.
            if let Some(folder) = &folder {
                let _ = fs::remove_dir_all(folder);
            }
            if let Some(copy) = &copy {
                let _ = fs::remove_file(copy);
            }
        }
        #[cfg(not(test))]
        return Ok(started?);
    }
}

/// The Java to start the launcher with: its own, the one of the installed launcher, or a copy.
#[cfg(not(test))]
fn launcher_java(java_dir: &Path, system: Option<&LauncherJava>) -> Result<(PathBuf, Option<PathBuf>)> {
    if let Some(system) = system {
        return Ok((java_executable_file(&system.java_home), None));
    }
    if cfg!(windows) {
        let own_folder = java_dir.with_file_name(format!("jre-own-{}", std::process::id()));
        copy_java(java_dir, &own_folder)?;
        return Ok((java_executable_file(&own_folder), Some(own_folder)));
    }
    Ok((java_executable_file(java_dir), None))
}

#[cfg(test)]
fn launcher_java(java_dir: &Path, system: Option<&LauncherJava>) -> Result<(PathBuf, Option<PathBuf>)> {
    // No `bin` folder is copied in the checks.
    match system {
        Some(system) => Ok((java_executable_file(&system.java_home), None)),
        None => Ok((java_executable_file(java_dir), None)),
    }
}

#[cfg(not(test))]
fn start_launcher(java_exe: &Path, launcher_file: &Path, args: &[std::ffi::OsString], log: &Path) -> Result<Child> {
    let mut command = Command::new(java_exe);
    command
        .arg("-Dlauncher.noJavaCheck=true")
        .arg("-jar")
        .arg(launcher_file)
        .args(args);
    // A log that cannot be written must not stop the launch.
    if let Ok(output) = File::create(log) {
        if let Ok(errors) = output.try_clone() {
            command.stdout(output).stderr(errors);
        }
    }
    Ok(command.spawn()?)
}

/// The checks do not start a launcher: the command it would be started with is the log.
#[cfg(test)]
fn start_launcher(java_exe: &Path, launcher_file: &Path, args: &[std::ffi::OsString], log: &Path) -> Result<Child> {
    // A start of another test, or in the background: nothing is started and nothing is written.
    if !crate::config::in_pretend() {
        return Err(anyhow::anyhow!("Access is denied. (os error 5)"));
    }
    let refused = match env::var("PRETEND_SPAWN_FAILS").as_deref() {
        Ok("1") => true,
        Ok("launcher") => crate::config::in_pretend() && launcher_file.file_name().is_some_and(|name| name == "HaswellTest.exe"),
        _ => false,
    };
    if refused {
        return Err(anyhow::anyhow!("Access is denied. (os error 5)"));
    }
    let line = format!(
        "{} -Dlauncher.noJavaCheck=true -jar {} {}",
        java_exe.display(),
        launcher_file.display(),
        args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ")
    );
    let _ = fs::write(log, line);
    // Never started for real: the prestarter exits right after this in any case.
    Ok(Command::new(java_exe).spawn()?)
}

/// Copies the `bin` folder of Java, which is all the launcher runs from.
fn copy_java(java_dir: &Path, copy: &Path) -> Result<()> {
    let bin = copy.join("bin");
    fs::create_dir_all(&bin).with_context(|| format!("Cannot create {}", bin.display()))?;
    let files = fs::read_dir(java_dir.join("bin"))
        .with_context(|| format!("Cannot read the bin folder of {}", java_dir.display()))?;
    for entry in files.flatten() {
        // A file that cannot be copied shows up when the launcher is started with it.
        let _ = fs::copy(entry.path(), bin.join(entry.file_name()));
    }
    Ok(())
}

/// A copy of this file in the game folder, e.g. `prestarter-own-HaswellTest.exe`.
fn copy_of_this_file(store: &Path) -> Option<PathBuf> {
    let current_exe = env::current_exe().ok()?;
    let name = current_exe.file_name()?;
    let copy = store.join(format!("{OWN_COPY}{}", name.to_string_lossy()));
    fs::copy(&current_exe, &copy).ok().map(|_| copy)
}

/// Folders in `updates` that start with `jre-own-<number of a prestarter that is gone>`.
pub fn old_java_copies(names: &[OsString], own: &str, running: impl Fn(u32) -> bool) -> Vec<OsString> {
    names
        .iter()
        .filter(|name| {
            let name = name.to_string_lossy();
            let pid = name.strip_prefix("jre-own-").and_then(|pid| pid.parse::<u32>().ok());
            pid.is_some_and(|pid| name != own && !running(pid))
        })
        .cloned()
        .collect()
}

/// Java folders of launcher starts that are over.
pub fn remove_java_copies(store: &Path) {
    #[cfg(test)]
    if !crate::config::in_pretend_or_alone() {
        return;
    }
    let own = format!("jre-own-{}", std::process::id());
    let Ok(entries) = fs::read_dir(store.join("updates")) else {
        return;
    };
    let names: Vec<OsString> = entries.flatten().map(|entry| entry.file_name()).collect();
    for name in old_java_copies(&names, &own, process_running) {
        let _ = fs::remove_dir_all(store.join("updates").join(name));
    }
}

#[cfg(windows)]
fn process_running(pid: u32) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    // SAFETY: the handle is closed again if one was opened.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            false
        } else {
            CloseHandle(handle);
            true
        }
    }
}

#[cfg(not(windows))]
fn process_running(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_java_folders_of_finished_starts_only() {
        let names: Vec<OsString> = ["jre-own-10", "jre-own-11", "jre-own-12", "jre-27.0.1.1-winX64", "jre-own-x"]
            .iter()
            .map(OsString::from)
            .collect();
        let old = old_java_copies(&names, "jre-own-12", |pid| pid == 11);
        assert_eq!(old, vec![OsString::from("jre-own-10")]);
    }
}
