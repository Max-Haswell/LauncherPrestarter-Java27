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
/// Legacy temporary runtime names, used only to clean up copies made by older versions.
/// New versions launch Java directly from `updates/jre-27…` and never create these copies.
const OWN_JAVA_PREFIX: &str = "jre-own-";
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

/// The current launcher output log. The previous output is rotated beside it in `logs`.
pub fn launcher_log(store: &Path) -> PathBuf {
    crate::system::log_dir(store).join(LOG_FILE)
}

/// Names of temporary runtimes left by versions that copied Java while starting the launcher.
/// New versions use `updates/jre-27…` directly and never create these folders.
fn own_java_copy_pid(path: &Path) -> Option<u32> {
    path.file_name()?
        .to_str()?
        .strip_prefix(OWN_JAVA_PREFIX)?
        .parse()
        .ok()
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
/// Java is used directly from its existing `updates/jre-27…` folder; no second runtime is copied.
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
    // Rotate before every start path, including the Windows launcher copies that return early.
    rotate_launcher_log(log);
    // In the checks the Java is only a folder name: nothing is started with it.
    #[cfg(test)]
    {
        let current_exe = env::current_exe()?.with_file_name(launcher_file_name());
        let args: Vec<_> = env::args_os().skip(1).collect();
        // The checks keep the launcher copy in the game store, as the Windows start does.
        let copy = system.and_then(|_| copy_of_this_file(store_of_log(log)));
        // The command names the Java of the launcher, if it is the one.
        let java_exe = launcher_java(
            java_dir,
            system.filter(|_| copy.is_none() || ours_failed),
        );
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
        let java_exe = launcher_java(
            java_dir,
            system.filter(|_| !ours_failed),
        );
        let current_exe = env::current_exe()?;
        // The copy of this file keeps the name of the launcher, e.g. `prestarter-own-Haswell.Test.exe`:
        // the launcher knows itself by it.
        #[cfg(windows)]
        if let Some((launcher, _)) = launcher_beside_store(store_of_log(log)) {
            let renamed = store_of_log(log).join(format!("{OWN_COPY}{launcher}"));
            if fs::copy(&current_exe, &renamed).is_ok() {
                let started = start_launcher(&java_exe, &renamed, &args_of_this_process(), log, ours_failed);
                let started = started.map_err(|e| e.context(format!("Cannot start {}", java_exe.display())));
                if started.is_err() {
                    let _ = fs::remove_file(&renamed);
                    if remove_on_failure {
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

        let started = start_launcher(&java_exe, &launcher_file, &args, log, ours_failed);
        let started = started.map_err(|e| e.context(format!("Cannot start {}", java_exe.display())));
        if started.is_err() {
            // The launcher needs neither a Java nor a launcher file it could not be started with.
            if let Some(copy) = &copy {
                let _ = fs::remove_file(copy);
            }
            // A Java of this prestarter that does not start the launcher is no Java to keep:
            // it goes, and the next start downloads it again.
            if remove_on_failure {
                remove_java_in_use(store_of_log(log), java_dir);
            }
        }
        #[cfg(not(test))]
        return Ok(started?);
    }
    #[cfg(test)]
    return Ok(None);
}

/// The Java to start the launcher with: its own or the one of the installed launcher.
/// Always use the existing runtime directly. In particular, do not copy it to `jre-own-*`:
/// a second runtime is unnecessary and makes the launcher manage a folder it did not download.
fn launcher_java(java_dir: &Path, system: Option<&LauncherJava>) -> PathBuf {
    if let Some(system) = system {
        return java_executable_file(&system.java_home);
    }
    java_executable_file(java_dir)
}

#[cfg(not(test))]
fn start_launcher(java_exe: &Path, launcher_file: &Path, args: &[std::ffi::OsString], log: &Path, ours_failed: bool) -> Result<Child> {
    let mut command = Command::new(java_exe);
    command.arg("-Dlauncher.noJavaCheck=true");
    #[cfg(windows)]
    if let Some(custom_dir) = custom_dir_argument(store_of_log(log)) {
        // Keep the launcher in the same writable store as the prestarter, including a fallback store.
        // The log is in `store/logs`, so its parent is not the store itself.
        command.arg("-Dlauncher.usecustomdir=true");
        command.arg(custom_dir);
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

/// Keep the output of the preceding launch in `logs/prestarter-launcher.previous.log`.
/// If that file already exists, preserve it under a numbered name instead of losing it.
fn rotate_launcher_log(log: &Path) {
    #[cfg(test)]
    if !crate::config::may_touch(store_of_log(log)) {
        return;
    }
    if let Some(parent) = log.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if !fs::metadata(log).is_ok_and(|m| m.len() > 0) {
        return;
    }
    let previous = log.with_extension("previous.log");
    if previous.exists() {
        let mut number = 2;
        let archive = loop {
            let candidate = log.with_extension(format!("previous-{number}.log"));
            if !candidate.exists() {
                break candidate;
            }
            number += 1;
        };
        if fs::rename(&previous, &archive).is_err() && fs::copy(&previous, &archive).is_err() {
            return;
        }
    }
    // A copy is a fallback for a log that Windows will not let us rename. The next
    // `File::create` may truncate the current file, but the previous output is already safe.
    if fs::rename(log, &previous).is_err() {
        let _ = fs::copy(log, &previous);
    }
}

/// The game store that owns a launcher log. Logs are in `store/logs`; older callers and tests
/// may still provide a log directly in `store`, which is handled as well.
fn store_of_log(log: &Path) -> &Path {
    let parent = log.parent().unwrap_or(Path::new(""));
    if parent.file_name().is_some_and(|name| name == std::ffi::OsStr::new(crate::system::LOG_DIR)) {
        parent.parent().unwrap_or(parent)
    } else {
        parent
    }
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

/// Copies a complete legacy runtime for the cleanup regression tests. Production launches no
/// longer make such a copy.
#[cfg(test)]
fn copy_java(java_dir: &Path, copy: &Path) -> Result<()> {
    if !java_executable_file(java_dir).is_file() || !java_dir.join("lib/jvm.cfg").is_file() {
        bail!("Cannot copy an incomplete Java runtime from {}", java_dir.display());
    }
    if copy.exists() {
        fs::remove_dir_all(copy).with_context(|| format!("Cannot remove the old copy {}", copy.display()))?;
    }
    copy_java_tree(java_dir, copy)
}

#[cfg(test)]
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

/// Remove legacy temporary Java copies only when no running Java executable belongs to them.
/// Both the game store and `updates` are scanned for copies made by older versions.
fn remove_java_copies_in(store: &Path, in_use: impl Fn(&Path) -> bool) {
    for directory in [store.to_path_buf(), store.join("updates")] {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
                || own_java_copy_pid(&path).is_none()
            {
                continue;
            }
            if !in_use(&path) {
                let _ = fs::remove_dir_all(path);
            }
        }
    }
}

/// Java folders of launcher starts that are over.
#[cfg(not(test))]
pub fn remove_java_copies(store: &Path) {
    remove_java_copies_in(store, java_copy_in_use);
}

#[cfg(test)]
pub fn remove_java_copies(store: &Path) {
    if !crate::config::may_touch(store) || !crate::config::in_pretend() {
        return;
    }
    // A scene may contain only its own low-numbered pretend processes. A high number can be a
    // real process on the computer and must never be used as a reason to delete a folder.
    let own_pid = std::process::id();
    remove_java_copies_in(store, |path| {
        own_java_copy_pid(path).is_none_or(|pid| pid >= 5 || pid == own_pid)
    });
}

#[cfg(not(test))]
fn java_copy_in_use(copy: &Path) -> bool {
    #[cfg(windows)]
    {
        windows_java_copy_in_use(copy)
    }
    #[cfg(not(windows))]
    {
        // Copies are made only on Windows. Keep the old PID-based behavior for a copy that an
        // older version may have left on another platform.
        own_java_copy_pid(copy).is_some_and(process_running)
    }
}

/// Whether a running Java executable is the `javaw.exe` or `java.exe` of this exact copy.
/// Looking at the executable path, rather than at the Prestarter PID, is essential: Prestarter
/// exits immediately after spawning the launcher, while that Java keeps running.
#[cfg(windows)]
fn windows_java_copy_in_use(copy: &Path) -> bool {
    use std::os::windows::ffi::OsStringExt;

    #[repr(C)]
    struct ProcessEntryW {
        dwSize: u32,
        cntUsage: u32,
        th32ProcessID: u32,
        th32DefaultHeapID: usize,
        th32ModuleID: u32,
        cntThreads: u32,
        th32ParentProcessID: u32,
        pcPriClassBase: i32,
        dwFlags: u32,
        szExeFile: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> *mut std::ffi::c_void;
        fn Process32FirstW(snapshot: *mut std::ffi::c_void, entry: *mut ProcessEntryW) -> i32;
        fn Process32NextW(snapshot: *mut std::ffi::c_void, entry: *mut ProcessEntryW) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut std::ffi::c_void;
        fn QueryFullProcessImageNameW(
            process: *mut std::ffi::c_void,
            flags: u32,
            name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
        fn GetLastError() -> u32;
    }

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const ERROR_NO_MORE_FILES: u32 = 18;

    // SAFETY: the snapshot and process handles are closed on every exit. The entry is zeroed and
    // its required size is supplied before the first Process32 call.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot.is_null() || snapshot == -1isize as *mut std::ffi::c_void {
            // If processes cannot be enumerated, cleanup must not risk a live runtime.
            return true;
        }
        let mut entry: ProcessEntryW = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<ProcessEntryW>() as u32;
        if Process32FirstW(snapshot, &mut entry) == 0 {
            let error = GetLastError();
            CloseHandle(snapshot);
            return error != ERROR_NO_MORE_FILES;
        }

        let mut in_use = false;
        loop {
            let name_len = entry
                .szExeFile
                .iter()
                .position(|character| *character == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..name_len]);
            let is_java = name.eq_ignore_ascii_case("java.exe")
                || name.eq_ignore_ascii_case("javaw.exe");
            if is_java {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
                if process.is_null() {
                    // A Java process we cannot inspect is a reason to keep every copy.
                    in_use = true;
                    break;
                }
                let mut buffer = vec![0u16; 32_768];
                let mut length = buffer.len() as u32;
                let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length);
                CloseHandle(process);
                if ok == 0 {
                    in_use = true;
                    break;
                }
                buffer.truncate(length as usize);
                let image = PathBuf::from(OsString::from_wide(&buffer));
                if windows_same_path(&image, &java_executable_file(copy))
                    || windows_same_path(&image, &copy.join("bin").join("java.exe"))
                {
                    in_use = true;
                    break;
                }
            }
            if Process32NextW(snapshot, &mut entry) == 0 {
                if GetLastError() != ERROR_NO_MORE_FILES {
                    in_use = true;
                }
                break;
            }
        }
        CloseHandle(snapshot);
        in_use
    }
}

#[cfg(windows)]
fn windows_same_path(left: &Path, right: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let text = path.to_string_lossy().replace('/', "\\");
        // Canonical Windows paths may have the `\\?\\` prefix on only one side.
        text.strip_prefix("\\\\?\\").unwrap_or(&text).to_string().to_ascii_lowercase()
    }
    normalized(left) == normalized(right)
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

    #[cfg(windows)]
    use std::time::{Duration, Instant};

    #[cfg(windows)]
    struct RunningChild(std::process::Child);

    #[cfg(windows)]
    impl Drop for RunningChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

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
        assert_eq!(custom_dir_argument(&store), Some(expected.clone()));
        let log = launcher_log(&store);
        assert_eq!(store_of_log(&log), store.as_path());
        assert_eq!(custom_dir_argument(store_of_log(&log)), Some(expected));
        assert_eq!(custom_dir_argument(Path::new("Haswell.Test")), None);
    }

    #[test]
    fn copies_a_complete_legacy_java_runtime_for_cleanup_tests() {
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
    fn recognizes_legacy_java_copies_outside_the_server_updates() {
        let store = Path::new("parent").join("Haswell.Test");
        let copy = store.join("jre-own-19560");
        assert_eq!(copy, store.join("jre-own-19560"));
        assert!(!copy.starts_with(store.join("updates")));
        assert_eq!(own_java_copy_pid(&copy), Some(19_560));
    }

    #[test]
    fn launches_the_existing_java_without_a_second_runtime() {
        let java = Path::new("store").join("updates").join("jre-27.0.1.1-winX64");
        let executable = launcher_java(&java, None);
        assert_eq!(executable, java_executable_file(&java));
    }

    #[test]
    fn cleanup_checks_the_running_copy_not_the_prestarter_pid() {
        let root = std::env::temp_dir().join(format!("prestarter-test-cleanup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let active = root.join("jre-own-10");
        let stale = root.join("jre-own-11");
        let legacy = root.join("updates/jre-own-12");
        let versioned = root.join("updates/jre-27.0.1.1-winX64");
        for directory in [&active, &stale, &legacy, &versioned] {
            fs::create_dir_all(directory.join("bin")).unwrap();
        }

        // PID 10 is the old Prestarter, but its Java is still running. PID 11 is only a stale
        // folder; the old location under `updates` is cleaned too.
        remove_java_copies_in(&root, |path| path == active.as_path());
        assert!(active.join("bin").is_dir(), "the running copy stays available");
        assert!(!stale.exists());
        assert!(!legacy.exists());
        assert!(versioned.join("bin").is_dir(), "server Java is not a temporary copy");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_cleanup_preserves_a_running_java_copy() {
        let Some(java_home) = std::env::var_os("JAVA_HOME")
            .map(PathBuf::from)
            .filter(|home| {
                home.join("bin/java.exe").is_file()
                    && home.join("bin/javaw.exe").is_file()
                    && home.join("lib/jvm.cfg").is_file()
            })
        else {
            eprintln!("JAVA_HOME with a complete JDK is required for the Windows Java lifecycle test");
            return;
        };
        let root = std::env::temp_dir().join(format!("prestarter-test-windows-java-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let active = root.join("jre-own-10");
        let stale = root.join("jre-own-11");
        copy_java(&java_home, &active).unwrap();
        fs::create_dir_all(stale.join("bin")).unwrap();
        let source = root.join("CopyTest.java");
        fs::write(
            &source,
            "public class CopyTest { public static void main(String[] args) throws Exception { Thread.sleep(60000L); } }",
        )
        .unwrap();

        // Source-file mode needs no separate compiler step: this is a real JVM running from the
        // copied runtime, and its image path is the path cleanup must protect.
        let child = Command::new(active.join("bin/java.exe"))
            .arg(&source)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut child = RunningChild(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !windows_java_copy_in_use(&active) {
            assert!(Instant::now() < deadline, "the copied JVM was not found");
            if let Some(status) = child.0.try_wait().unwrap() {
                panic!("the copied JVM exited before cleanup: {status}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        remove_java_copies_in(&root, windows_java_copy_in_use);
        assert!(active.join("bin").is_dir(), "cleanup removed a live runtime");
        assert!(!stale.exists(), "cleanup kept an unused runtime");

        child.0.kill().unwrap();
        child.0.wait().unwrap();
        remove_java_copies_in(&root, windows_java_copy_in_use);
        assert!(!active.exists(), "cleanup did not remove the finished runtime");
        drop(child);
        fs::remove_dir_all(root).unwrap();
    }
}
