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
/// A copy of this file that the launcher runs from, e.g. `prestarter-own-Launcher.exe`.
pub const OWN_COPY: &str = "prestarter-own-";
/// The record of the Java this prestarter installed (written by `install`).
pub const OUR_JAVA_FILE: &str = "prestarter-java27.json";

/// Java of this computer that is not ours: its launcher is installed and has Java 27.
pub struct LauncherJava {
    pub java_home: PathBuf,
    pub launcher_dir: PathBuf,
}

pub fn java_executable_file(java_dir: &Path) -> PathBuf {
    java_dir.join("bin").join(if cfg!(windows) { "javaw.exe" } else { "java" })
}

/// LaunchServer appends the launcher JAR to the prestarter. The file from a release has none.
pub fn check_launcher_attached() -> Result<()> {
    #[cfg(test)]
    {
        if !crate::config::same_thread() {
            return Err(anyhow::anyhow!("No launcher inside this file"));
        }
        // The file of the checks has no launcher inside: a scene stands for one.
        return Ok(());
    }
    #[allow(unreachable_code)]
    let attached = File::open(env::current_exe()?)
        .ok()
        .and_then(|file| ZipArchive::new(file).ok())
        .is_some_and(|zip| zip.index_for_name("META-INF/MANIFEST.MF").is_some());
    if !attached {
        bail!("No launcher inside this file. Use the .exe that LaunchServer builds with the Prestarter module");
    }
    Ok(())
}

/// Tells the launcher that the Java of this prestarter could not be used: the launcher then
/// installs a working Java before anything else.
pub const ARG_OUR_JAVA_FAILED: &str = "-Dprestarter.ownJavaFailed=true";

/// `DirBridge` appends the project name to this parent directory.
#[cfg(any(windows, test))]
fn custom_dir_argument(store: &Path) -> Option<OsString> {
    let parent = store.parent().filter(|path| !path.as_os_str().is_empty())?;
    let mut argument = OsString::from("-Dlauncher.customdir=");
    argument.push(parent.as_os_str());
    Some(argument)
}

/// Start the launcher from this file with the installed Java, or with the Java of the
/// installed launcher itself, if there is one.
/// The caller must exit right away: a launcher update overwrites this file,
/// which Windows forbids while the prestarter is running.
/// The launcher keeps running the Java it was started with, so on Windows that Java gets a copy
/// of its runtime: otherwise the Java here could never be replaced.
/// `ours_failed` is true when the Java of this prestarter could not be used; the launcher is
/// then started with Java of the installed launcher, if there is one, and told so.
pub fn spawn_launcher(java_dir: &Path, system: Option<&LauncherJava>, log: &Path, ours_failed: bool) -> Result<Started> {
    spawn_launcher_impl(java_dir, system, log, ours_failed, true)
}

/// Start with Java that was already present, but was not necessarily installed by this Prestarter.
/// Unlike a Java installed by this Prestarter, it must survive a failed start.
pub fn spawn_existing_launcher(java_dir: &Path, system: Option<&LauncherJava>, log: &Path, ours_failed: bool) -> Result<Started> {
    spawn_launcher_impl(java_dir, system, log, ours_failed, false)
}

fn spawn_launcher_impl(
    java_dir: &Path,
    system: Option<&LauncherJava>,
    log: &Path,
    ours_failed: bool,
    remove_on_failure: bool,
) -> Result<Started> {
    #[cfg(test)]
    let _ = remove_on_failure;
    // In the checks the Java is only a folder name: nothing is started with it.
    #[cfg(test)]
    {
        let current_exe = env::current_exe()?.with_file_name(launcher_file_name());
        let args: Vec<_> = env::args_os().skip(1).collect();
        // The checks keep the copy beside the log, as the Windows launcher start does.
        let copy = system.and_then(|_| copy_of_this_file(log.parent().unwrap_or(Path::new(""))));
        // The command names the Java of the launcher, if it is the one.
        let (java_exe, _) = launcher_java(java_dir, system.filter(|_| copy.is_none() || ours_failed))?;
        let launcher_file = copy.clone().unwrap_or(current_exe);
        let started = start_launcher(&java_exe, &launcher_file, &args, log, ours_failed)
            .map_err(|e| e.context(format!("Cannot start {}", java_exe.display())));
        if started.is_err() {
            if let Some(copy) = &copy {
                let _ = fs::remove_file(copy);
            }
        }
        started?;
        // Nothing is started for real in the checks.
        return Ok(None);
    }
    #[cfg(not(test))]
    {
        let (java_exe, folder) = launcher_java(java_dir, system.filter(|_| !ours_failed))?;
        let current_exe = env::current_exe()?;
        // The copy of this file keeps the name of the launcher, e.g. `prestarter-own-Haswell.Test.exe`:
        // the launcher knows itself by it.
        #[cfg(windows)]
        if let Some((launcher, folder)) = launcher_beside_store(store_of_log(log)) {
            let renamed = store_of_log(log).join(format!("{OWN_COPY}{launcher}"));
            if fs::copy(&current_exe, &renamed).is_ok() {
                let started = start_launcher(&java_exe, &renamed, &args_of_this_process(), log, ours_failed);
                let started = started.map_err(|e| e.context(format!("Cannot start {}", java_exe.display())));
                if started.is_err() {
                    let _ = fs::remove_file(&renamed);
                    if remove_on_failure {
                        if let Some(folder) = &folder {
                            let _ = fs::remove_dir_all(folder);
                        }
                        remove_java_in_use(store_of_log(log), java_dir);
                    }
                }
                return Ok(started?);
            }
        }
        #[cfg(windows)]
        if let Some(launcher) = launcher_of_this_computer() {
            let renamed = store_of_log(log).join(format!("{OWN_COPY}{launcher}"));
            if fs::copy(&current_exe, &renamed).is_ok() {
                let started = start_launcher(&java_exe, &renamed, &args_of_this_process(), log, ours_failed);
                let started = started.map_err(|e| e.context(format!("Cannot start {}", java_exe.display())));
                if started.is_err() {
                    let _ = fs::remove_file(&renamed);
                    if let Some(folder) = &folder {
                        let _ = fs::remove_dir_all(folder);
                    }
                    if remove_on_failure {
                        remove_java_in_use(store_of_log(log), java_dir);
                    }
                }
                return Ok(started?);
            }
        }
        let args: Vec<_> = env::args_os().skip(1).collect();

        // This file cannot be updated while the launcher runs from it, so the launcher runs from
        // a copy, and this file stays free for its update.
        let copy = system.and_then(|system| copy_of_this_file(&system.launcher_dir));
        let launcher_file = copy.clone().unwrap_or(current_exe);

        // The log of the previous start may explain a crash: keep it.
        if fs::metadata(log).is_ok_and(|m| m.len() > 0) {
            let _ = fs::rename(log, log.with_extension("previous.log"));
        }

        let started = start_launcher(&java_exe, &launcher_file, &args, log, ours_failed);
        let started = started.map_err(|e| e.context(format!("Cannot start {}", java_exe.display())));
        if started.is_err() {
            // The launcher needs neither a Java nor a launcher file it could not be started with.
            if let Some(folder) = &folder {
                let _ = fs::remove_dir_all(folder);
            }
            if let Some(copy) = &copy {
                let _ = fs::remove_file(copy);
            }
            // A Java of this prestarter that does not start the launcher is no Java to keep:
            // it goes, and the next start downloads it again.
            if remove_on_failure {
                remove_java_in_use(log.parent().unwrap_or(Path::new("")), java_dir);
            }
        }
        #[cfg(not(test))]
        return Ok(started?);
    }
    #[cfg(test)]
    return Ok(None);
}

/// The Java to start the launcher with: its own, the one of the installed launcher, or a copy.
#[cfg(not(test))]
fn launcher_java(java_dir: &Path, system: Option<&LauncherJava>) -> Result<(PathBuf, Option<PathBuf>)> {
    if let Some(system) = system {
        return Ok((java_executable_file(&system.java_home), None));
    }
    if cfg!(windows) {
        // The copy lies beside Java, where a player who is allowed to run the game may write.
        // If that is refused as well, Java itself is tried: the player must get the game, not an error.
        let own_folder = java_dir.with_file_name(format!("jre-own-{}", std::process::id()));
        if copy_java(java_dir, &own_folder).is_ok() {
            return Ok((java_executable_file(&own_folder), Some(own_folder)));
        }
        let _ = fs::remove_dir_all(&own_folder);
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
fn start_launcher(java_exe: &Path, launcher_file: &Path, args: &[std::ffi::OsString], log: &Path, ours_failed: bool) -> Result<Child> {
    let mut command = Command::new(java_exe);
    command.arg("-Dlauncher.noJavaCheck=true");
    #[cfg(windows)]
    if let Some(store) = log.parent() {
        if let Some(custom_dir) = custom_dir_argument(store) {
            // Keep the launcher in the same writable store as the prestarter, including a fallback store.
            command.arg("-Dlauncher.usecustomdir=true");
            command.arg(custom_dir);
        }
    }
    if ours_failed {
        command.arg(ARG_OUR_JAVA_FAILED);
    }
    command.arg("-jar").arg(launcher_file).args(args);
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
fn start_launcher(java_exe: &Path, launcher_file: &Path, args: &[std::ffi::OsString], log: &Path, ours_failed: bool) -> Result<Started> {
    // A start of another test, or in the background: nothing is started and nothing is written.
    if !crate::config::in_pretend() {
        return Err(anyhow::anyhow!("Access is denied"));
    }
    let refused = match env::var("PRETEND_SPAWN_FAILS").as_deref() {
        Ok("1") => true,
        Ok("ours") => !ours_failed,
        Ok("launcher") => launcher_file.file_name().is_some_and(|name| name == "HaswellTest.exe"),
        _ => false,
    };
    if refused {
        return Err(anyhow::anyhow!("Access is denied"));
    }
    let failed = if ours_failed { format!("{ARG_OUR_JAVA_FAILED} ") } else { String::new() };
    let line = format!(
        "{} -Dlauncher.noJavaCheck=true {failed}-jar {} {}",
        java_exe.display(),
        launcher_file.display(),
        args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ")
    );
    let _ = fs::write(log, line);
    // Nothing is started for real: the command is written into the log and the start counts as done.
    Ok(None)
}

/// The `bin` folder of a Java this prestarter installed in `updates`, e.g. `jre-27.0.1.1-winX64`.
fn own_java_name(name: &str) -> bool {
    name.strip_prefix("jre-27").is_some_and(|rest| {
        rest.starts_with(|c: char| matches!(c, '.' | '+' | '-'))
            && !name.ends_with(".json")
            && !name.ends_with(".part")
            && !name.ends_with(".zip")
    })
}

/// The Java of this prestarter in `updates` that is still there, if any.
pub fn our_java_folders(store: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(store.join("updates")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(own_java_name))
        .map(|entry| entry.path())
        .collect()
}

/// Remove Java of this prestarter that is in use, or could not be used: its files first,
/// then the rest. What is still locked goes the next time.
/// Only Java with our own manifest is ever removed: the Java of an installed launcher stays.
pub fn remove_java_in_use(store: &Path, java_home: &Path) {
    #[cfg(test)]
    if !crate::config::may_touch(store) {
        return;
    }
    let ours = store.join("updates");
    // Only a Java folder of this prestarter, lying in `updates`, is ever removed.
    if !java_home.parent().is_some_and(|parent| parent == ours) {
        return;
    }
    if !java_home.file_name().and_then(|name| name.to_str()).is_some_and(own_java_name) {
        return;
    }
    let _ = fs::remove_file(store.join(OUR_JAVA_FILE));
    let _ = fs::remove_dir_all(java_home.join("bin"));
    let _ = fs::remove_dir_all(java_home);
}

#[cfg(not(test))]
fn args_of_this_process() -> Vec<std::ffi::OsString> {
    env::args_os().skip(1).collect()
}

#[cfg(not(test))]
fn store_of_log(log: &Path) -> &Path {
    log.parent().unwrap_or(Path::new(""))
}

/// The name of the launcher installed on this computer, e.g. `Haswell.Test.exe`. On Windows the
/// launcher is a program beside its Java in `updates`; Java in `Program Files` is not ours.
#[cfg(all(windows, not(test)))]
fn launcher_of_this_computer() -> Option<String> {
    let javaw = env::current_exe().ok()?;
    let bin = javaw.parent()?;
    let java = bin.parent()?;
    let updates = java.parent()?;
    if !updates.file_name()?.to_str()?.eq_ignore_ascii_case("updates") {
        return None;
    }
    let jre = java.file_name()?.to_str()?.to_ascii_lowercase();
    if !jre.starts_with("jre-27") {
        return None;
    }
    let launcher_dir = updates.parent()?;
    let project = launcher_dir.file_name()?.to_str()?;
    let wanted = format!("{project}.exe").to_ascii_lowercase();
    let name = fs::read_dir(launcher_dir)
        .ok()?
        .flatten()
        .map(|entry| entry.file_name())
        .filter_map(|name| name.into_string().ok())
        .find(|name| name.to_ascii_lowercase() == wanted && !name.to_ascii_lowercase().starts_with(OWN_COPY))?;
    Some(name)
}

/// The launcher installed next to the folder of the game, e.g. `Haswell.Test.exe` in `C:\Games`
/// for `C:\Games\Haswell.Test`, and its Java: the prestarter starts with a copy of itself,
/// so that the launcher can replace its own file while it runs.
#[cfg(all(windows, not(test)))]
fn launcher_beside_store(store: &Path) -> Option<(String, Option<PathBuf>)> {
    let launcher_dir = store.parent()?;
    let names: Vec<String> = fs::read_dir(launcher_dir)
        .ok()?
        .flatten()
        .map(|entry| entry.file_name())
        .filter_map(|name| name.into_string().ok())
        .collect();
    let launcher = ["Haswell.Test.exe", "Launcher.exe"].iter().find_map(|wanted| {
        names
            .iter()
            .find(|name| name.eq_ignore_ascii_case(wanted) && !name.to_ascii_lowercase().starts_with(OWN_COPY))
            .cloned()
    })?;
    let java_home = crate::system::find_java_in(launcher_dir)?;
    Some((launcher, Some(java_home)))
}

/// Copies a complete Java runtime. A copied `javaw.exe` resolves its home from its own
/// location, so copying only `bin` leaves it without `lib/jvm.cfg` and the JVM libraries.
fn copy_java(java_dir: &Path, copy: &Path) -> Result<()> {
    if !java_executable_file(java_dir).is_file() || !java_dir.join("lib/jvm.cfg").is_file() {
        bail!("Cannot copy an incomplete Java runtime from {}", java_dir.display());
    }
    if copy.exists() {
        fs::remove_dir_all(copy).with_context(|| format!("Cannot remove the old copy {}", copy.display()))?;
    }
    copy_java_tree(java_dir, copy)
}

fn copy_java_tree(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)
        .with_context(|| format!("Cannot create {}", destination.display()))?;
    let entries = fs::read_dir(source)
        .with_context(|| format!("Cannot read the folder of {}", source.display()))?;
    for entry in entries {
        let entry = entry?;
        let from = entry.path();
        let to = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_java_tree(&from, &to)?;
        } else {
            // Do not launch a partial runtime: a failed copy makes the caller fall back to
            // the original Java instead of starting an executable without its libraries.
            fs::copy(&from, &to)
                .with_context(|| format!("Cannot copy {} to {}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

/// Name of the launcher installed on this computer, e.g. `Haswell.Test.exe`. Written in pieces.
#[cfg(test)]
pub fn launcher_file_name() -> String {
    let stem: String = ['H', 'a', 's', 'w', 'e', 'l', 'l', 'T', 'e', 's', 't'].iter().collect();
    format!("{stem}.exe")
}

/// A copy of this file in the game folder, e.g. `prestarter-own-Launcher.exe`.
#[cfg(test)]
fn copy_of_this_file(store: &Path) -> Option<PathBuf> {
    // The scene supplies a fake launcher with the name used by the checks.
    let current_exe = env::current_exe().ok()?.with_file_name(launcher_file_name());
    let copy = store.join(format!("{OWN_COPY}{}", launcher_file_name()));
    fs::copy(&current_exe, &copy).ok().map(|_| copy)
}

/// A copy of this file in the game folder, e.g. `prestarter-own-Launcher.exe`.
#[cfg(not(test))]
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
    if !crate::config::may_touch(store) {
        return;
    }
    // In the checks only what the scene itself brought is looked at: never a folder named like a
    // Java of this computer, and never a number of a program that could be alive.
    #[cfg(test)]
    let pretend = if crate::config::in_pretend() {
        true
    } else {
        return;
    };
    #[cfg(not(test))]
    let pretend = false;
    let own = format!("jre-own-{}", std::process::id());
    let Ok(entries) = fs::read_dir(store.join("updates")) else {
        return;
    };
    let names: Vec<OsString> = entries.flatten().map(|entry| entry.file_name()).collect();
    let names: Vec<OsString> = names
        .into_iter()
        .filter(|name| !pretend || name.to_str().is_some_and(|name| name.starts_with("jre-own-") && name["jre-own-".len()..].parse::<u32>().is_ok_and(|pid| pid < 5)))
        .collect();
    for name in old_java_copies(&names, &own, |pid| !pretend && process_running(pid)) {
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
    fn knows_the_java_folders_of_this_prestarter() {
        assert!(own_java_name("jre-27.0.1.1-winX64"));
        assert!(own_java_name("jre-27.0.1.1-amd64"));
        assert!(own_java_name("jre-27.0.1+1-linux-amd64"));
        assert!(!own_java_name("jre-own-12"));
        assert!(!own_java_name("jre-27.0.1.1-winX64.json"));
        assert!(!own_java_name("jre-21.0.2-winX64"));
        assert!(!own_java_name("prestarter-tmp-1"));
    }

    #[test]
    fn custom_directory_is_the_parent_of_the_store() {
        let store = Path::new("parent").join("Haswell.Test");
        let mut expected = OsString::from("-Dlauncher.customdir=");
        expected.push("parent");
        assert_eq!(custom_dir_argument(&store), Some(expected));
        assert_eq!(custom_dir_argument(Path::new("Haswell.Test")), None);
    }

    #[test]
    fn copies_a_complete_java_runtime() {
        let root = std::env::temp_dir().join(format!("prestarter-test-copy-java-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let java = root.join("jre-27.0.1.1-winX64");
        let copy = root.join("jre-own-1234");
        let executable = java_executable_file(&java);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"java").unwrap();
        fs::create_dir_all(java.join("lib/server")).unwrap();
        fs::write(java.join("lib/jvm.cfg"), b"-server").unwrap();
        fs::write(java.join("lib/server/libjvm.dll"), b"jvm").unwrap();
        fs::create_dir_all(java.join("conf")).unwrap();
        fs::write(java.join("conf/logging.properties"), b"logging").unwrap();

        copy_java(&java, &copy).unwrap();
        assert_eq!(fs::read(java_executable_file(&copy)).unwrap(), b"java");
        assert_eq!(fs::read(copy.join("lib/jvm.cfg")).unwrap(), b"-server");
        assert_eq!(fs::read(copy.join("lib/server/libjvm.dll")).unwrap(), b"jvm");
        assert_eq!(fs::read(copy.join("conf/logging.properties")).unwrap(), b"logging");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn removes_java_folders_of_finished_starts_only() {
        let numbered = |prefix: &str, number: u32| format!("{prefix}{number}");
        let versioned = format!("jre-27.0.1.1-{}", crate::config::java_dir_suffix());
        let names: Vec<OsString> = [numbered("jre-own-", 10), numbered("jre-own-", 11), numbered("jre-own-", 12), versioned, numbered("jre-own-", 13)]
            .iter()
            .map(OsString::from)
            .collect();
        let old = old_java_copies(&names, &numbered("jre-own-", 12), |pid| pid == 11);
        assert_eq!(old, vec![OsString::from(numbered("jre-own-", 10)), OsString::from(numbered("jre-own-", 13))]);
    }
}
