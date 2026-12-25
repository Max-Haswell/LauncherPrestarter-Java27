//! Starts of the launcher, tested with a pretend server and a pretend Java.
#![allow(dead_code, unused_imports, clippy::all)]

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{config, download, install, launch_only_installed_java, prepare_and_launch, start_download, system};

/// The Java program of a Java folder, e.g. `bin/javaw.exe` in `…\jre-27.0.1.1-winX64`.
fn java_program(home: &Path) -> String {
    home.join("bin").join(if cfg!(windows) { "javaw.exe" } else { "java" }).display().to_string()
}

fn java_path() -> String {
    format!("jre/bin/{}", if cfg!(windows) { "javaw.exe" } else { "java" })
}

fn tar_gz(file: &str) -> Vec<u8> {
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    let mut header = tar::Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o755);
    header.set_cksum();
    builder.append_data(&mut header, file, &b"java"[..]).unwrap();
    builder.into_inner().unwrap().finish().unwrap()
}

fn sha256_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

struct Scene {
    root: PathBuf,
    store: PathBuf,
    system: PathBuf,
    log: PathBuf,
    guard: Option<std::sync::MutexGuard<'static, ()>>,
}

fn make_java(dir: &Path, version: &str) {
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join(java_path().trim_start_matches("jre/")), b"java").unwrap();
    fs::write(dir.join("release"), format!("IMPLEMENTOR=\"BellSoft\"\nJAVA_VERSION=\"{version}\"\nOS_ARCH=\"x86_64\"\n")).unwrap();
}

impl Scene {
    fn new(name: &str) -> Scene {
        // Never the real folder of this computer, whatever the temporary folder of this computer is,
        // and never a folder that is not there: every folder of a scene is made here and by it alone.
        let real = config::real_store_dir().unwrap_or_default();
        let base = if std::env::temp_dir() == real {
            real.join("checks")
        } else {
            std::env::temp_dir()
        };
        let root = base.join(format!("prestarter-check-{name}-{}", std::process::id()));
        eprintln!("  .. scene folder: {}", root.display());
        if fs::read_dir(&root).is_ok_and(|mut entries| entries.next().is_some()) {
            eprintln!("  .. the folder of the scene was there before");
        }
        let _ = fs::remove_dir_all(&root);
        let (store, system) = (root.join("store"), root.join("system"));
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(&system).unwrap();
        fs::write(std::env::current_exe().unwrap().parent().unwrap().join("HaswellTest.exe"), b"exe").unwrap();
        let guard = Some(config::pretend(&store, &system));
        config::refuse_starting(None);
        system::pretend_no_free_space(std::thread::current().id());
        config::pretend_system(&system);
        config::pretend_urls(&[&config::pretend_address()]);
        system::BOXES.lock().unwrap().clear();
        let log = store.join("prestarter-launcher.log");
        Scene { root, store, system, log, guard }
    }

    /// Java of the launcher installed on this computer.
    fn system_java(&self, version: &str) -> PathBuf {
        let home = self.system.join("updates").join(format!("jre-{version}-{}", config::java_dir_suffix()));
        make_java(&home, version);
        home
    }

    /// Java installed earlier by this prestarter.
    fn our_java(&self, version: &str) -> PathBuf {
        let home = self.store.join("updates").join(format!("jre-{version}-{}", config::java_dir_suffix()));
        make_java(&home, version);
        let archive = tar_gz(&java_path());
        let manifest = format!(
            "{{\n  \"version\": \"{version}\",\n  \"filename\": \"jre-{version}-windows-amd64.zip\",\n  \"size\": 9,\n  \"sha256\": \"{}\"\n}}",
            sha256_of(&archive)
        );
        fs::write(self.store.join("prestarter-java27.json"), manifest).unwrap();
        home
    }

    /// The pretend server answers with Java of this version, and it can be downloaded.
    fn offer(&self, version: &str, damaged: bool) {
        // A damaged archive stands for a damaged download: its manifest has the checksum of another one.
        let java = java_path();
        let archive = tar_gz(if damaged { "jre/bin/other" } else { &java });
        let manifest = download::Manifest {
            version: version.into(),
            filename: format!("jre-{version}.tar.gz"),
            size: archive.len() as u64,
            sha256: if damaged { sha256_of(&tar_gz(&java_path())) } else { sha256_of(&archive) },
        };
        config::pretend_offer(manifest, archive);
    }

    /// The pretend server offers Java of this version, but the download breaks off every time.
    fn offer_breaking_off(&self, version: &str) {
        let archive = tar_gz(&java_path());
        let manifest = download::Manifest {
            version: version.into(),
            filename: format!("jre-{version}.tar.gz"),
            size: archive.len() as u64,
            sha256: sha256_of(&archive),
        };
        config::pretend_offer(manifest, archive);
        config::pretend_interrupt("The download is incomplete");
    }

    /// Java installed earlier by this prestarter that did not start the launcher: the last start
    /// said so, and this Java is still in its folder.
    fn failed_java_of_ours(&self, version: &str) -> PathBuf {
        let home = self.our_java(version);
        fs::write(self.store.join("prestarter-own-java-failed"), sha256_of(&tar_gz(&java_path()))).unwrap();
        home
    }

    fn start(&self, reinstall: bool, fresh: bool, use_system: bool) -> Result<(), String> {
        self.begin(reinstall, fresh, use_system).wait()
    }

    /// The same start, in a thread of its own: `wait` ends it when a start waits for ever.
    fn begin(&self, reinstall: bool, fresh: bool, use_system: bool) -> Start {
        let _ = &self.guard;
        eprintln!("start: preparing");
        let (finish, done) = std::sync::mpsc::channel();
        let _ = std::thread::spawn(move || {
            let result = prepare_and_launch(reinstall, fresh, use_system, Duration::ZERO, &|_| {}).map_err(|e| format!("{e:#}"));
            let _ = finish.send(result);
        });
        Start { done }
    }

    /// Java of ours that lies in the folder of the game and has no manifest of ours:
    /// it is there, and it could not be installed by us.
    fn stray_java(&self, version: &str) -> PathBuf {
        let home = self.our_folder(version);
        make_java(&home, version);
        home
    }

    /// The Java program of a Java folder: `bin/javaw.exe` on Windows, `bin/java` elsewhere.
    fn program(&self, home: &Path) -> String {
        java_program(home)
    }

    /// The launcher could not be started when its Java had this in its path: "javaw.exe" on Windows.
    fn refuse_starting(&self, java_of_the_launcher: Option<&Path>) {
        config::refuse_starting(java_of_the_launcher);
    }

    /// The command the launcher was started with.
    fn command(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn prestarter_log(&self) -> String {
        fs::read_to_string(self.store.join("prestarter.log")).unwrap_or_default()
    }

    /// Another Java of the launcher on this computer, in its own folder.
    fn other_system_java(&self, version: &str) -> PathBuf {
        let home = self.root.join("system2").join("updates").join(format!("jre-{version}-{}", config::java_dir_suffix()));
        make_java(&home, version);
        config::pretend_system(&self.root.join("system2"));
        home
    }

    fn our_folder(&self, version: &str) -> PathBuf {
        self.store.join("updates").join(format!("jre-{version}-{}", config::java_dir_suffix()))
    }

    fn copy(&self) -> PathBuf {
        self.store.join("prestarter-own-HaswellTest.exe")
    }
}

/// A start in a thread of its own. It must end in a few seconds: a start that waits
/// for ever fails its test with a plain sentence instead of stopping all the tests after it.
struct Start {
    done: std::sync::mpsc::Receiver<Result<(), String>>,
}

impl Start {
    fn wait(self) -> Result<(), String> {
        match self.done.recv_timeout(Duration::from_secs(25)) {
            Ok(result) => {
                eprintln!("start: done");
                result
            }
            Err(_) => {
                eprintln!("start: WAITS FOR EVER");
                Err("The start never ended".to_string())
            }
        }
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
        let _ = fs::remove_file(std::env::current_exe().unwrap().parent().unwrap().join("HaswellTest.exe"));
        config::pretend_end();
        // The next scene may begin.
        drop(self.guard.take());
    }
}

#[test]
fn installs_java_from_the_server_and_starts_it() {
    let s = Scene::new("first");
    let home = s.system_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    s.start(false, false, false).unwrap();
    assert!(s.our_folder("27.0.1.1").join("bin").is_dir());
    assert!(s.command().contains("jre-27.0.1.1-") && s.command().contains("-Dlauncher.noJavaCheck=true -jar"), "{}", s.command());
    assert!(!s.command().contains("prestarter-own-"), "no copy without an installed launcher: {}", s.command());
    assert!(home.join("bin").is_dir(), "the Java of the launcher is not touched");
}

#[test]
fn starts_with_java_of_the_installed_launcher_if_server_is_unreachable() {
    let s = Scene::new("offline-system");
    let home = s.system_java("27.0.1.1");
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&home.join("bin").join("javaw.exe").display().to_string()), "{}", s.command());
    assert!(!s.store.join("prestarter-java27.json").exists(), "nothing was installed");
    assert!(s.prestarter_log().contains("Starting with the Java in"));
}

#[test]
fn installs_the_java_of_the_server_if_it_is_newer() {
    let s = Scene::new("newer");
    s.offer("27.0.1.1", false);
    // Nothing installed yet: the Java of the server is installed, and the launcher is started with it.
    s.start(false, false, true).unwrap();
    assert!(s.our_folder("27.0.1.1").join("bin").is_dir());
    assert!(!s.command().contains(&s.system.display().to_string()), "{}", s.command());

    // The same Java is offered again: nothing is downloaded, the installed one starts the launcher.
    let again = s.system_java("27.0.1.1");
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&s.program(&s.our_folder("27.0.1.1"))), "{}", s.command());
    assert!(again.join("bin").is_dir(), "the launcher's Java is untouched");
}

#[test]
fn uses_our_java_first_and_keeps_server_updates() {
    let s = Scene::new("ours");
    s.system_java("27.0.1.1");
    let home = s.our_java("27.0.1.1");
    s.offer("27.0.1.1", false);
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&home.join("bin").join("javaw.exe").display().to_string()), "{}", s.command());
    assert_eq!(config::pretend_requests(), 1);

    // Newer Java of the server replaces ours.
    let s = Scene::new("ours-newer");
    let system_home = s.system_java("27.0.1.1");
    s.our_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    // The Java of the launcher is the one of the server already: nothing is installed for this player,
    // and the Java of this prestarter that lies in the folder of the game is left alone.
    s.start(false, false, true).unwrap();
    assert!(s.our_folder("27.0.0.1").join("bin").is_dir());

    // Without the Java of the launcher a newer Java of the server replaces ours.
    let s = Scene::new("ours-replaced");
    let system_home = s.system_java("27.0.0.1");
    s.our_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    s.start(false, false, true).unwrap();
    assert!(s.our_folder("27.0.1.1").join("bin").is_dir());
    assert!(!s.store.join("updates").join(format!("jre-27.0.0.1-{}", config::java_dir_suffix())).exists(), "the old Java of ours is gone, nobody deleted it by hand");
    assert!(system_home.join("bin").is_dir());
}

#[test]
fn starts_with_a_copy_of_the_exe_beside_an_installed_launcher() {
    // The server cannot be reached and the Java of the launcher starts the launcher, from a copy of this file.
    let s = Scene::new("copy-system");
    s.system_java("27.0.1.1");
    s.start(false, false, true).unwrap();
    assert!(s.command().contains(&format!("-jar {}", s.copy().display())), "{}", s.command());
    assert!(s.copy().is_file());
    assert!(!s.command().contains("-Dprestarter.ownJavaFailed=true"), "{}", s.command());
}

#[test]
fn decides_which_java_in_use_may_stay() {
    let s = Scene::new("in-use");
    let target = s.our_folder("27.0.1.1");
    fs::create_dir_all(&target).unwrap();
    // Java of the launcher on this computer: never ours to move.
    s.system_java("27.0.1.1");
    assert!(!install::may_stay_in_use(&s.store, &target));
    // No Java of ours installed yet.
    assert!(!install::may_stay_in_use(&s.store, &target));
    // Our Java of another version, still in the folder.
    s.our_java("27.0.0.1");
    assert!(install::may_stay_in_use(&s.store, &target));
    assert!(!install::may_stay_in_use(&s.store, &s.our_folder("27.0.0.1")));
}

#[test]
fn failed_java_is_forgotten_and_its_folder_removed() {
    let s = Scene::new("nostart");
    // The server answers with a Java that starts the launcher everywhere else, but here it does not start.
    s.system_java("27.0.1.1");
    s.offer("27.0.1.1", false);
    std::env::set_var("PRETEND_SPAWN_FAILS", "1");
    let error = s.start(false, false, true).unwrap_err();
    let expected = format!("Cannot start the launcher: Cannot start {}: Access is denied", s.program(&s.our_folder("27.0.1.1")));
    assert_eq!(error, expected);
    assert!(!s.store.join("prestarter-java27.json").exists(), "the Java that cannot start is forgotten");
    assert!(!s.store.join("updates").join(format!("jre-own-{}", std::process::id())).exists(), "its folder is removed");
}

#[test]
fn falls_back_to_the_java_of_the_launcher() {
    // Every test has a folder of its own, so that the log of one is never the log of another.
    let s = Scene::new("fallback-first");
    // The Java of the launcher is another one: the Java of the server is installed, cannot start the
    // launcher, and the game is started with the Java of the launcher instead.
    let system_home = s.system_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    std::env::set_var("PRETEND_SPAWN_FAILS", "1");
    s.start(false, false, true).unwrap();
    assert!(s.prestarter_log().contains("Trying the Java in"));
    assert!(s.command().starts_with(&system_home.join("bin").join("javaw.exe").display().to_string()), "{}", s.command());
}

#[test]
fn explains_why_nothing_worked() {
    let s = Scene::new("offline");
    let error = s.start(false, false, true).unwrap_err();
    assert!(error.contains("Request failed") && error.contains("Cannot use the folder"), "{error}");
    assert!(s.prestarter_log().contains("Request failed"), "the log has the reason");
    let s = Scene::new("damaged");
    s.offer("27.0.1.1", true);
    let error = s.start(false, false, true).unwrap_err();
    assert!(error.contains("Checksum mismatch"), "{error}");
    assert!(!s.store.join("prestarter-java27.json").exists(), "nothing damaged is installed");
}

#[test]
fn fresh_reinstall_downloads_from_the_beginning() {
    let s = Scene::new("fresh");
    s.offer("27.0.1.1", true);
    assert!(s.start(false, false, true).unwrap_err().contains("Checksum mismatch"));
    let names = || {
        let mut names: Vec<String> = fs::read_dir(&s.store).unwrap().flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    };
    let before = names();
    assert!(s.start(true, true, true).unwrap_err().contains("Checksum mismatch"));
    assert_eq!(names(), before, "a damaged download leaves nothing behind, and starts from the beginning");
}

#[test]
fn cleaner_leaves_java_alone() {
    // Numbers of folders that no program has as its number.
    let s = Scene::new("clean");
    let updates = s.store.join("updates");
    fs::create_dir_all(updates.join(format!("jre-27.0.1.1-{}/bin", config::java_dir_suffix()))).unwrap();
    fs::create_dir_all(updates.join("jre-own-2/bin")).unwrap();
    fs::create_dir_all(updates.join(format!("jre-own-{}/bin", std::process::id()))).unwrap();
    fs::create_dir_all(s.store.join("prestarter-tmp-7/unpacked")).unwrap();
    fs::create_dir_all(s.store.join("prestarter-replaced-7")).unwrap();
    install::remove_temp_folders(&s.store);
    crate::runner::remove_java_copies(&s.store);
    assert!(updates.join(format!("jre-27.0.1.1-{}/bin", config::java_dir_suffix())).is_dir());
    assert!(!updates.join("jre-own-2").exists());
    assert!(updates.join(format!("jre-own-{}", std::process::id())).exists());
    assert!(!s.store.join("prestarter-tmp-7").exists());
    assert!(!s.store.join("prestarter-replaced-7").exists());
}

#[test]
fn a_failed_java_is_never_used_again_and_the_java_of_the_launcher_is_the_way_out() {
    let s = Scene::new("failed-before");
    let system_home = s.system_java("27.0.1.1");
    let ours = s.failed_java_of_ours("27.0.1.1");
    s.offer("27.0.1.1", false);
    // The Java of ours did not start the launcher the last time. The same Java lies in the folder of
    // the game and in the launcher: the launcher's Java starts the launcher, and nothing is downloaded.
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&s.program(&system_home)), "{}", s.command());
    assert!(s.command().contains("-Dprestarter.ownJavaFailed=true"), "{}", s.command());
    assert!(ours.join("bin").is_dir());
    assert!(s.prestarter_log().contains("Trying the Java in"), "{}", s.prestarter_log());
}

#[test]
fn every_check_has_a_scene_of_its_own() {
    // A test without a scene of its own would do nothing at all and fail in ways that say nothing.
    let s = Scene::new("own-scene");
    assert!(config::in_pretend() && config::same_thread());
    assert!(config::may_touch(&s.store) && !config::may_touch(&s.system));
}

#[test]
fn java_in_the_folder_without_our_manifest_is_left_alone() {
    let s = Scene::new("stray");
    let stray = s.stray_java("27.0.0.1");
    let system_home = s.system_java("27.0.1.1");
    // There is a Java in the folder of the game that this prestarter did not install: it is neither
    // replaced nor removed, and the launcher starts with the Java of the launcher.
    s.start(false, false, true).unwrap();
    assert!(stray.join("bin").is_dir(), "nobody deletes it by hand, and nothing here deletes it either");
    assert!(s.command().starts_with(&s.program(&system_home)), "{}", s.command());

    // The player asked for the Java of the installed launcher: the launcher starts with it at once.
    let _ = fs::remove_file(&s.log);
    launch_only_installed_java(Duration::ZERO, &|_| {}).unwrap();
    assert!(s.command().starts_with(&s.program(&system_home)), "{}", s.command());
}

#[test]
fn reads_java_version_from_release_file() {
    let release = "IMPLEMENTOR=\"Whoever\"\nJAVA_VERSION=\"27.0.1.1\"\nOS_ARCH=\"x86_64\"";
    assert_eq!(system::java_release_version(release).as_deref(), Some("27.0.1.1"));
    assert_eq!(system::java_release_version("OS_ARCH=\"x86_64\""), None);
}

#[cfg(windows)]
#[test]
fn starts_with_the_java_of_the_launcher_if_java_cannot_be_installed() {
    let s = Scene::new("install-fails");
    let system_home = s.system_java("27.0.0.1");
    // The server answers with another Java, but the download is interrupted and there is no Java of ours.
    s.offer_breaking_off("27.0.1.1");
    s.start(false, false, true).unwrap();
    assert!(s.prestarter_log().contains("Trying the Java in"), "{}", s.prestarter_log());
    assert!(s.command().starts_with(&system_home.join("bin").join("javaw.exe").display().to_string()), "{}", s.command());
}

#[cfg(windows)]
#[test]
fn reinstall_uses_the_java_of_the_launcher_if_nothing_else_works() {
    let s = Scene::new("reinstall-fails");
    let system_home = s.system_java("27.0.1.1");
    s.our_java("27.0.0.1");
    s.offer_breaking_off("27.0.1.1");
    // The player pressed "Reinstall Java", the server does not help: the game still starts,
    // with the Java of the launcher, and the Java of the launcher itself is still there.
    s.start(true, true, true).unwrap();
    assert!(s.command().starts_with(&system_home.join("bin").join("javaw.exe").display().to_string()), "{}", s.command());
    assert!(!s.command().contains("-Dprestarter.ownJavaFailed=true"), "{}", s.command());
}

#[cfg(windows)]
#[test]
fn keeps_the_installed_java_if_the_server_fails_during_reinstall() {
    let s = Scene::new("reinstall-offline");
    let home = s.our_java("27.0.1.1");
    // The player pressed "Reinstall Java" and the server cannot be reached: the Java that is
    // already installed is kept, and the game starts with it.
    s.start(true, false, true).unwrap();
    assert!(s.command().starts_with(&home.join("bin").join("javaw.exe").display().to_string()), "{}", s.command());
}

#[cfg(windows)]
#[test]
fn fails_once_and_never_again() {
    let mut s = Scene::new("never-ends");
    // The thread that goes on with this scene is the one that plays it from now on.
    let player = std::thread::current().id();
    // The Java of the launcher is another one: the Java of the server is tried first, as it should be.
    let system_home = s.system_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    // What the player saw: Java was installed, the launcher could not be started, over and over.
    s.refuse_starting(None);
    let error = s.start(false, false, true).unwrap_err();
    assert!(error.contains("Access is denied"), "{error}");
    assert!(!s.store.join("prestarter-java27.json").exists(), "the Java that cannot start is forgotten");

    // The next try starts the launcher with the Java of the launcher, and says that the Java of this
    // prestarter could not be used. The start waits 20 seconds before it starts: long enough to look.
    std::env::set_var("PRETEND_STARTS_FOR_EVER", "20");
    let _ = fs::remove_file(&s.log);
    let (done, started) = std::sync::mpsc::channel();
    let never_ending = std::thread::spawn(move || {
        // The scene of this test is played here from now on: only this thread pretends.
        config::plays_the_scene_of(std::thread::current().id());
        let result = prepare_and_launch(false, false, true, Duration::ZERO, &|_| {});
        let _ = done.send(());
        result
    });
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    let prestarter_log = loop {
        let log = s.prestarter_log();
        if log.contains("Starting with the Java in") || Instant::now() > until {
            break log;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(prestarter_log.contains(&format!("Starting with the Java in {}", system_home.display())), "{prestarter_log}");

    // The next scene ends this start at once and is the only one that pretends anything from now on.
    // This scene gives its turn away while the other start still runs: that one does not need it yet.
    config::pretend_end();
    drop(s.guard.take());
    s.guard = Some(config::pretend_as(player, &s.store, &s.system));
    let t = Scene::new("after");
    config::refuse_starting(Some(&system_home));
    let result = never_ending.join().unwrap();
    let command = t.command();
    assert!(command.contains(&format!("-jar {}", t.copy().display())), "{command}");
    assert!(result.is_ok(), "the launcher started: {result:?}");
}

#[cfg(windows)]
#[test]
fn failed_java_is_forgotten_and_the_launcher_still_starts() {
    let s = Scene::new("fallback-nostart");
    // The Java of the launcher is another one, and the server offers a third: that one is installed,
    // cannot start the launcher, and the game starts with the Java of the launcher.
    let system_home = s.system_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    // Java of ours cannot start the launcher; the Java of the launcher can.
    s.refuse_starting(Some(&system_home));
    s.start(false, false, true).unwrap();
    assert!(s.prestarter_log().contains("Trying the Java in"));
    assert!(s.command().contains(&format!("-jar {}", s.copy().display())), "{}", s.command());
}

