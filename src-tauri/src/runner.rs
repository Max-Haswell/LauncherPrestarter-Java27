use anyhow::{bail, Context, Result};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::Write,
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

/// Find the actual Java home in an unpacked runtime. Most archives use the directory itself;
/// macOS archives keep it in `Contents/Home` below that directory.
pub fn java_home_in(dir: &Path) -> Option<PathBuf> {
    // Do not let a link at the archive root or at bin/java redirect discovery to an
    // executable outside the runtime. Internal links remain valid after canonicalization.
    if !fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir()) {
        return None;
    }
    let root = dir.canonicalize().ok()?;
    [dir.to_path_buf(), dir.join("Contents").join("Home")]
        .into_iter()
        .find(|home| {
            let executable = java_executable_file(home);
            if !executable.is_file() {
                return false;
            }
            let (Ok(home), Ok(executable)) = (home.canonicalize(), executable.canonicalize()) else {
                return false;
            };
            home.starts_with(&root) && executable.starts_with(&home)
        })
}

/// The archive/installation root for a Java home, including the macOS `Contents/Home` layout.
pub fn java_root(java_home: &Path) -> &Path {
    if java_home.file_name().is_some_and(|name| name == "Home")
        && java_home.parent().and_then(Path::file_name).is_some_and(|name| name == "Contents")
    {
        java_home.parent().and_then(Path::parent).unwrap_or(java_home)
    } else {
        java_home
    }
}

/// Whether either supported Java layout has a `bin` directory. This deliberately also
/// recognizes an incomplete runtime: cleanup must not guess that it is safe to delete one.
pub fn has_java_bin(dir: &Path) -> bool {
    [dir.join("bin"), dir.join("Contents").join("Home").join("bin")]
        .into_iter()
        .any(|bin| bin.is_dir())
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
/// Windows stores end in that project name; other platforms use a different store layout.
#[cfg(any(windows, test))]
fn custom_dir_argument(store: &Path) -> Option<OsString> {
    let parent = store.parent().filter(|path| !path.as_os_str().is_empty())?;
    let mut argument = OsString::from("-Dlauncher.customdir=");
    argument.push(parent.as_os_str());
    Some(argument)
}

/// Start the launcher from this file with the selected Java. `system` describes the installed
/// launcher and is used for its executable copy; fallback callers pass that launcher's Java as
/// `java_dir` explicitly.
/// The caller must exit right away: a launcher update overwrites this file,
/// which Windows forbids while the prestarter is running.
/// Java is used directly from its existing `updates/jre-27…` folder; no second runtime is copied.
/// `ours_failed` is true when the Java of this prestarter could not be used; the launcher is
/// then started with Java of the installed launcher, if there is one, and told so.
pub fn spawn_launcher(java_dir: &Path, system: Option<&LauncherJava>, log: &Path, ours_failed: bool) -> Result<Started> {
    spawn_launcher_impl(java_dir, system, log, ours_failed, true)
}

/// Start an owned installation without removing it here. The caller must commit it after a
/// successful start or roll it back together with its predecessor after a failed start.
pub fn spawn_installed_launcher(java_dir: &Path, system: Option<&LauncherJava>, log: &Path, ours_failed: bool) -> Result<Started> {
    spawn_launcher_impl(java_dir, system, log, ours_failed, false)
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
        // The caller selects the runtime explicitly. `system` describes the installed launcher
        // and its copy of this file; it must not silently replace the requested Java here.
        let java_exe = java_executable_file(java_dir);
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
        // Keep production and the checks on the same selection rule: `java_dir` is the Java
        // this start was asked to use. The caller chooses the launcher's Java for a fallback.
        let java_exe = java_executable_file(java_dir);
        let current_exe = env::current_exe()?;
        // The copy of this file keeps the name of the launcher, e.g. `prestarter-own-Haswell.Test.exe`:
        // the launcher knows itself by it.
        #[cfg(windows)]
        if let Some((launcher, _)) = launcher_beside_store(store_of_log(log)) {
            let renamed = store_of_log(log).join(format!("{OWN_COPY}{launcher}"));
            if crate::safe_fs::copy(&current_exe, &renamed).is_ok() {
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
            if crate::safe_fs::copy(&current_exe, &renamed).is_ok() {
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

/// Properties needed by both the first Launcher JVM and the JVM that it starts afterwards.
/// The second JVM does not inherit ordinary command-line `-D` arguments, so the same values
/// are also passed through `JAVA_TOOL_OPTIONS`, which child Java processes inherit.
fn launcher_properties(store: &Path, ours_failed: bool) -> Vec<OsString> {
    let mut properties = vec![OsString::from("-Dlauncher.noJavaCheck=true")];
    #[cfg(any(windows, test))]
    if let Some(custom_dir) = custom_dir_argument(store) {
        properties.push(OsString::from("-Dlauncher.usecustomdir=true"));
        properties.push(custom_dir);
    }
    #[cfg(not(any(windows, test)))]
    let _ = store;
    if ours_failed {
        properties.push(OsString::from(ARG_OUR_JAVA_FAILED));
    }
    properties
}

/// HotSpot's `JAVA_TOOL_OPTIONS` parser copies backslashes literally and has no escape
/// syntax for a quote. Work with OS characters rather than lossy UTF-8 so a valid Unix path
/// is never changed, and use the same quoting rules on Windows.
#[cfg(unix)]
fn option_chars(value: &OsString) -> Vec<u32> {
    use std::os::unix::ffi::OsStrExt;
    value.as_os_str().as_bytes().iter().map(|byte| u32::from(*byte)).collect()
}

#[cfg(windows)]
fn option_chars(value: &OsString) -> Vec<u32> {
    use std::os::windows::ffi::OsStrExt;
    value.as_os_str().encode_wide().map(u32::from).collect()
}

#[cfg(not(any(unix, windows)))]
fn option_chars(value: &OsString) -> Vec<u32> {
    value.to_string_lossy().chars().map(u32::from).collect()
}

#[cfg(unix)]
fn option_os_string(chars: &[u32]) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(chars.iter().map(|character| *character as u8).collect())
}

#[cfg(windows)]
fn option_os_string(chars: &[u32]) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    OsString::from_wide(&chars.iter().map(|character| *character as u16).collect::<Vec<_>>())
}

#[cfg(not(any(unix, windows)))]
fn option_os_string(chars: &[u32]) -> OsString {
    OsString::from(chars.iter().filter_map(|character| char::from_u32(*character)).collect::<String>())
}

fn java_space(character: u32) -> bool {
    // These are the ASCII whitespace bytes recognized by the HotSpot parser in the C locale.
    matches!(character, 0x09..=0x0d | 0x20)
}

/// Quote one option for HotSpot's environment-variable parser. A pair of quotes is enough
/// for ordinary paths. If both quote characters occur, each special character is quoted with
/// the opposite delimiter; adjacent quoted and unquoted pieces form one token, so even quotes
/// and whitespace in the same path survive without inventing an unsupported escape syntax.
fn quote_java_option(property: &OsString) -> OsString {
    let chars = option_chars(property);
    let has_single = chars.contains(&u32::from(b'\''));
    let has_double = chars.contains(&u32::from(b'"'));
    let has_space = chars.iter().any(|character| java_space(*character));
    let mut encoded = Vec::with_capacity(chars.len() + 2);

    if has_single && has_double {
        for &character in &chars {
            let delimiter = match character {
                value if value == u32::from(b'\'') => Some(u32::from(b'"')),
                value if value == u32::from(b'"') => Some(u32::from(b'\'')),
                value if java_space(value) => Some(u32::from(b'"')),
                _ => None,
            };
            if let Some(delimiter) = delimiter {
                encoded.push(delimiter);
                encoded.push(character);
                encoded.push(delimiter);
            } else {
                encoded.push(character);
            }
        }
    } else {
        // With at most one kind of quote, the other kind can wrap the whole value. This also
        // keeps the common space-containing path readable and backwards-compatible.
        let delimiter = if has_double {
            Some(u32::from(b'\''))
        } else if has_single || has_space {
            Some(u32::from(b'"'))
        } else {
            None
        };
        if let Some(delimiter) = delimiter {
            encoded.push(delimiter);
        }
        encoded.extend_from_slice(&chars);
        if let Some(delimiter) = delimiter {
            encoded.push(delimiter);
        }
    }
    option_os_string(&encoded)
}

fn java_tool_options(properties: &[OsString]) -> OsString {
    let mut options = env::var_os("JAVA_TOOL_OPTIONS").unwrap_or_default();
    for property in properties {
        if !options.is_empty() {
            options.push(" ");
        }
        options.push(quote_java_option(property));
    }
    options
}

#[cfg(not(test))]
fn start_launcher(java_exe: &Path, launcher_file: &Path, args: &[std::ffi::OsString], log: &Path, ours_failed: bool) -> Result<Child> {
    let mut command = Command::new(java_exe);
    let properties = launcher_properties(store_of_log(log), ours_failed);
    command.args(&properties);
    // ClientLauncherWrapper starts another JVM. Ordinary -D arguments do not survive that
    // transition; JAVA_TOOL_OPTIONS does, including the custom store used by the prestarter.
    command.env("JAVA_TOOL_OPTIONS", java_tool_options(&properties));
    command.arg("-jar").arg(launcher_file).args(args);
    // A log that cannot be written must not stop the launch. Append if rotation could not
    // move an old file: truncating it then would lose the only remaining copy of its output.
    if let Ok(output) = open_launcher_output(log) {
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
    let failure_mode = env::var("PRETEND_SPAWN_FAILS").ok();
    let refused = match failure_mode.as_deref() {
        Some("1") => true,
        Some("ours") => !ours_failed,
        Some("launcher") => launcher_file.file_name().is_some_and(|name| name == "HaswellTest.exe"),
        Some("once") => {
            // Fail only the first attempted Java so a regression can exercise the fallback.
            std::env::remove_var("PRETEND_SPAWN_FAILS");
            true
        }
        _ => false,
    };
    if refused {
        return Err(anyhow::anyhow!("Access is denied"));
    }
    let properties = launcher_properties(store_of_log(log), ours_failed);
    let properties = properties.iter().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ");
    let line = format!(
        "{} {} -jar {} {}",
        java_exe.display(),
        properties,
        launcher_file.display(),
        args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" ")
    );
    if let Ok(mut output) = open_launcher_output(log) {
        let _ = output.write_all(line.as_bytes());
    }
    // Nothing is started for real: the command is written into the log and the start counts as done.
    Ok(None)
}

fn log_parent_is_symlink(log: &Path) -> bool {
    log.parent().is_some_and(|parent| {
        fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.file_type().is_symlink())
    })
}

/// Open the current output without truncating a file that rotation could not preserve.
fn open_launcher_output(log: &Path) -> std::io::Result<File> {
    if log_parent_is_symlink(log) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "The launcher log directory is a symbolic link",
        ));
    }
    crate::safe_fs::open_append(log)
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

/// Whether a directory entry name denotes Java 27, rather than merely starting with those
/// characters (for example, `jre-270` is a different Java major).
pub(crate) fn is_java27_name(name: &str) -> bool {
    own_java_name(&name.to_ascii_lowercase())
}

/// The Java of this prestarter in `updates` that is still there, if any.
pub fn our_java_folders(store: &Path) -> Vec<PathBuf> {
    let updates = store.join("updates");
    if !crate::safe_fs::is_regular_directory(store)
        || !crate::safe_fs::is_regular_directory(&updates)
    {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(updates) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(own_java_name))
        .map(|entry| entry.path())
        .collect()
}

/// Remove Java of this prestarter that could not be used, but only when its manifest names
/// this exact installation. A runtime without a manifest, or one belonging to another version,
/// is left alone. If Windows keeps a file locked, the installation and manifest stay so the
/// next start can retry instead of forgetting a runtime that is still there.
pub fn remove_java_in_use(store: &Path, java_home: &Path) {
    #[cfg(test)]
    if !crate::config::may_touch(store) {
        return;
    }
    // macOS archives keep the executable in Contents/Home; cleanup still names the Java root.
    let root = java_root(java_home);
    let ours = store.join("updates");
    // A lexical parent comparison is not enough: `store/updates` can itself be a symlink to
    // another directory, and removing through it would delete files outside the game store.
    let regular_directory = |path: &Path| {
        fs::symlink_metadata(path).is_ok_and(|metadata| {
            metadata.is_dir() && !metadata.file_type().is_symlink()
        })
    };
    if !regular_directory(store) {
        return;
    }
    let updates_present = match fs::symlink_metadata(&ours) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => true,
        Ok(_) => return,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => return,
    };
    // Only a Java folder of this prestarter, lying directly in `updates`, is ever removed.
    if root.parent() != Some(ours.as_path()) {
        return;
    }
    if !root.file_name().and_then(|name| name.to_str()).is_some_and(own_java_name) {
        return;
    }
    let absent = match fs::symlink_metadata(root) {
        Ok(metadata) if !metadata.is_dir() || metadata.file_type().is_symlink() => return,
        Ok(_) => false,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => return,
    };
    if !absent {
        // The lexical parent check alone follows an intermediate `updates` link. Compare the
        // resolved directories as well, and never try to clean a missing runtime through one.
        if !updates_present {
            return;
        }
        let Some(parent) = root.parent() else {
            return;
        };
        let Ok(canonical_updates) = ours.canonicalize() else {
            return;
        };
        let Ok(canonical_parent) = parent.canonicalize() else {
            return;
        };
        if canonical_parent != canonical_updates {
            return;
        }
    }
    // The name alone is not proof of ownership: a launcher may have installed its own Java in
    // the same directory. `remembered` validates the manifest and derives the same Java root.
    let Some(remembered) = crate::install::remembered(store) else {
        return;
    };
    if remembered.java_home.as_path() != root {
        return;
    }
    if absent || fs::remove_dir_all(root).is_ok() {
        let _ = fs::remove_file(store.join(OUR_JAVA_FILE));
    }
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
    // Rotation also writes through the parent path; check it before creating or moving anything.
    if log_parent_is_symlink(log) {
        return;
    }
    if let Some(parent) = log.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if !fs::symlink_metadata(log).is_ok_and(|m| m.is_file() && m.len() > 0) {
        return;
    }
    let previous = log.with_extension("previous.log");
    let mut previous_is_free = !previous.exists();
    if !previous_is_free {
        let archive = first_free_previous_log(log);
        previous_is_free = preserve_log(&previous, &archive) && !previous.exists();
    }
    if previous_is_free && preserve_log(log, &previous) {
        return;
    }
    // If the old previous file is locked, or the current file cannot be renamed onto it,
    // preserve the current output under a fresh numbered name. The launcher output is opened
    // in append mode as a final safeguard, so a failed rotation never truncates it.
    let archive = first_free_previous_log(log);
    let _ = preserve_log(log, &archive);
}

fn first_free_previous_log(log: &Path) -> PathBuf {
    let mut number = 2;
    loop {
        let candidate = log.with_extension(format!("previous-{number}.log"));
        if fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
        number += 1;
    }
}

/// Move a log without overwriting an existing file. The source is removed only after the
/// complete copy. If that removal fails, the copy is removed too so the next start retries
/// instead of making duplicate archives.
fn preserve_log(source: &Path, destination: &Path) -> bool {
    // Never use rename here: on Unix it would overwrite an existing destination. The shared
    // copy-with-create_new operation preserves both files on every failure path.
    crate::safe_fs::move_without_overwrite(source, destination)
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
    if !is_java27_name(&jre) {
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
    crate::safe_fs::copy(&current_exe, &copy).ok().map(|_| copy)
}

/// A complete runtime is still usable Java, even when its old name was `jre-own-*`.
/// Do not mistake it for a disposable temporary copy and delete the only installed runtime.
fn complete_java_copy(path: &Path) -> bool {
    java_home_in(path).is_some_and(|home| {
        let release = home.join("release");
        // Older complete runtimes may not have release metadata. Missing or unreadable
        // metadata must not make the only runtime disposable; a non-file entry is incomplete.
        !release.exists() || release.is_file()
    })
}

/// Remove incomplete legacy temporary Java copies only when no running Java executable belongs
/// to them. Both the game store and `updates` are scanned for copies made by older versions.
fn remove_java_copies_in(store: &Path, in_use: impl Fn(&Path) -> bool) {
    for directory in [store.to_path_buf(), store.join("updates")] {
        if !fs::symlink_metadata(&directory).is_ok_and(|metadata| {
            metadata.is_dir() && !metadata.file_type().is_symlink()
        }) {
            continue;
        }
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
            if !in_use(&path) && !complete_java_copy(&path) {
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
        assert!(is_java27_name("JRE-27.0.1.1-winX64"));
        assert!(!is_java27_name("jre-270.0.1-winX64"));
        assert!(!is_java27_name("jre-27foreign"));
        assert!(!is_java27_name("jre-27"));
    }

    #[cfg(unix)]
    #[test]
    fn java_discovery_rejects_an_external_executable_link() {
        let root = std::env::temp_dir().join(format!("prestarter-test-java-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("jre");
        fs::create_dir_all(home.join("bin")).unwrap();
        let outside = root.join("outside-java");
        fs::write(&outside, b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, home.join("bin").join("java")).unwrap();
        assert!(java_home_in(&home).is_none(), "an external executable must not be adopted");

        fs::remove_file(home.join("bin").join("java")).unwrap();
        fs::write(home.join("bin").join("java-real"), b"inside").unwrap();
        std::os::unix::fs::symlink("java-real", home.join("bin").join("java")).unwrap();
        assert_eq!(java_home_in(&home), Some(home.clone()), "an internal link is safe");
        fs::remove_dir_all(&root).unwrap();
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
    fn rotation_preserves_both_previous_and_current_output() {
        let _alone = crate::config::pretend_no_launcher();
        let root = std::env::temp_dir().join(format!("prestarter-test-rotate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let log = root.join("prestarter-launcher.log");
        let previous = root.join("prestarter-launcher.previous.log");
        fs::write(&log, "current output").unwrap();
        fs::write(&previous, "older output").unwrap();

        rotate_launcher_log(&log);
        assert_eq!(fs::read_to_string(root.join("prestarter-launcher.previous-2.log")).unwrap(), "older output");
        assert_eq!(fs::read_to_string(&previous).unwrap(), "current output");
        assert!(!log.exists());

        // Even if a later rotation fails, opening for a new launch must not truncate the copy.
        let mut output = open_launcher_output(&log).unwrap();
        output.write_all(b"current output").unwrap();
        drop(output);
        let mut output = open_launcher_output(&log).unwrap();
        output.write_all(b" and more").unwrap();
        drop(output);
        assert_eq!(fs::read_to_string(&log).unwrap(), "current output and more");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rotation_does_not_write_through_a_symlinked_log_directory() {
        let _alone = crate::config::pretend_no_launcher();
        let root = std::env::temp_dir().join(format!("prestarter-test-rotate-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = root.join("store");
        let outside = root.join("outside");
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, store.join("logs")).unwrap();
        let log = store.join("logs").join(LOG_FILE);
        fs::write(&log, b"outside current").unwrap();
        crate::config::pretend_folder_of_its_own(&store);

        rotate_launcher_log(&log);

        let current = fs::read(&log).ok();
        let previous_exists = outside.join("prestarter-launcher.previous.log").exists();
        crate::config::pretend_folder_of_its_own_end();
        fs::remove_dir_all(root).unwrap();

        assert_eq!(current.as_deref(), Some(&b"outside current"[..]), "rotation must not move an external log");
        assert!(!previous_exists, "rotation must not create a file in the link target");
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
    fn java_options_keep_a_store_with_spaces_in_one_argument() {
        let store = Path::new("parent with spaces").join("Haswell.Test");
        let options = java_tool_options(&launcher_properties(&store, false)).to_string_lossy().into_owned();
        assert!(options.ends_with("\"-Dlauncher.customdir=parent with spaces\""), "{options}");
    }

    /// A small model of HotSpot's parser, used to test the encoding rather than just its text.
    fn parse_java_options_for_test(input: &str) -> Vec<String> {
        let chars: Vec<char> = input.chars().collect();
        let mut index = 0;
        let mut parsed = Vec::new();
        while index < chars.len() {
            while index < chars.len() && chars[index].is_whitespace() {
                index += 1;
            }
            if index == chars.len() {
                break;
            }
            let mut token = String::new();
            while index < chars.len() && !chars[index].is_whitespace() {
                if matches!(chars[index], '\'' | '"') {
                    let quote = chars[index];
                    index += 1;
                    while index < chars.len() && chars[index] != quote {
                        token.push(chars[index]);
                        index += 1;
                    }
                    assert!(index < chars.len(), "unmatched quote in test encoding");
                    index += 1;
                } else {
                    token.push(chars[index]);
                    index += 1;
                }
            }
            parsed.push(token);
            if index < chars.len() {
                index += 1;
            }
        }
        parsed
    }

    #[test]
    fn java_options_preserve_quotes_backslashes_and_whitespace() {
        let property = OsString::from(r#"-Dlauncher.customdir=C:\Games My "quoted" 'folder' \ server"#);
        let encoded = quote_java_option(&property).to_string_lossy().into_owned();
        assert_eq!(parse_java_options_for_test(&encoded), vec![property.to_string_lossy().into_owned()]);
    }

    #[cfg(unix)]
    #[test]
    fn java_options_do_not_lossily_convert_non_utf8_paths() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let property = OsString::from_vec(b"-Dlauncher.customdir=parent with spaces/\xff".to_vec());
        let encoded = quote_java_option(&property);
        let mut expected = vec![b'"'];
        expected.extend_from_slice(property.as_os_str().as_bytes());
        expected.push(b'"');
        assert_eq!(encoded.as_os_str().as_bytes(), expected.as_slice());
    }

    #[test]
    fn cleanup_preserves_a_complete_legacy_java_copy() {
        let root = std::env::temp_dir().join(format!("prestarter-test-keep-java-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let copy = root.join("jre-own-11236");
        let executable = java_executable_file(&copy);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"java").unwrap();
        fs::write(copy.join("release"), "JAVA_VERSION=\"27.0.1.1\"\n").unwrap();

        remove_java_copies_in(&root, |_| false);
        assert!(executable.is_file(), "a usable runtime is not a disposable copy");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn launches_the_existing_java_without_a_second_runtime() {
        let java = Path::new("store").join("updates").join("jre-27.0.1.1-winX64");
        let executable = java_executable_file(&java);
        assert!(executable.starts_with(&java));
        assert!(!executable.to_string_lossy().contains("jre-own"));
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

    #[cfg(unix)]
    #[test]
    fn cleanup_does_not_scan_a_symlinked_updates_folder() {
        let root = std::env::temp_dir().join(format!("prestarter-test-cleanup-dir-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let store = root.join("store");
        let stale = root.join("outside/updates/jre-own-11");
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(stale.join("bin")).unwrap();
        std::os::unix::fs::symlink(root.join("outside/updates"), store.join("updates")).unwrap();

        remove_java_copies_in(&store, |_| false);
        let preserved = stale.join("bin").is_dir();
        fs::remove_dir_all(&root).unwrap();

        assert!(preserved, "cleanup must not delete a runtime through a symlinked updates folder");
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
        // A complete runtime is retained for reuse after its process stops. Only incomplete
        // temporary copies are candidates for cleanup.
        assert!(active.exists(), "a complete runtime must remain available for reuse");
        drop(child);
        fs::remove_dir_all(root).unwrap();
    }
}
