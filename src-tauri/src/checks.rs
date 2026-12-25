//! Starts of the launcher, tested with a pretend server and a pretend Java.
#![allow(dead_code, unused_imports, clippy::all)]

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{config, download, install, prepare_and_launch, start_download, system};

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

    fn offer(&self, version: &str, damaged: bool) {
        // A damaged archive stands for a damaged download: its manifest has the checksum of another one.
        let java = java_path();
        let archive = tar_gz(if damaged { "jre/bin/other" } else { &java });
        let manifest = download::Manifest {
            version: version.into(),
            filename: format!("jre-{version}-windows-amd64.zip"),
            size: archive.len() as u64,
            sha256: if damaged { sha256_of(&tar_gz(&java_path())) } else { sha256_of(&archive) },
        };
        config::pretend_offer(manifest, archive);
    }

    fn start(&self, reinstall: bool, fresh: bool, use_system: bool) -> Result<(), String> {
        let _ = &self.guard;
        eprintln!("start: preparing");
        let result = prepare_and_launch(reinstall, fresh, use_system, Duration::ZERO, &|_| {});
        eprintln!("start: done");
        result.map_err(|e| format!("{e:#}"))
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
    s.offer("27.0.1.1", false);
    s.start(false, false, true).unwrap();
    assert!(s.our_folder("27.0.1.1").join("bin").is_dir());
    assert!(s.command().contains("jre-27.0.1.1-") && s.command().contains("-Dlauncher.noJavaCheck=true -jar"), "{}", s.command());
    assert!(!s.command().contains("prestarter-own-"), "no copy without an installed launcher: {}", s.command());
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
    s.system_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    s.start(false, false, true).unwrap();
    assert!(s.our_folder("27.0.1.1").join("bin").is_dir());
    assert!(!s.command().contains(&s.system.display().to_string()), "{}", s.command());
    assert!(s.system.join("updates").join(format!("jre-27.0.0.1-{}", config::java_dir_suffix())).join("bin").is_dir(), "the launcher's Java is untouched");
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
    s.start(false, false, true).unwrap();
    assert!(s.our_folder("27.0.1.1").join("bin").is_dir());
    assert!(!s.store.join("updates").join(format!("jre-27.0.0.1-{}", config::java_dir_suffix())).exists());
    assert!(system_home.join("bin").is_dir());
}

#[test]
fn starts_with_a_copy_of_the_exe_beside_an_installed_launcher() {
    let s = Scene::new("copy");
    s.system_java("27.0.1.1");
    s.offer("27.0.1.1", false);
    s.start(false, false, true).unwrap();
    assert!(s.copy().is_file());
    assert!(s.command().contains(&format!("-jar {}", s.copy().display())), "{}", s.command());

    let s = Scene::new("copy-system");
    s.system_java("27.0.1.1");
    s.start(false, false, true).unwrap();
    assert!(s.command().contains(&format!("-jar {}", s.copy().display())), "{}", s.command());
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
    s.offer("27.0.1.1", false);
    std::env::set_var("PRETEND_SPAWN_FAILS", "1");
    let error = s.start(false, false, true).unwrap_err();
    let expected = format!(
        "Cannot start the launcher: Cannot start {}: Access is denied",
        s.our_folder("27.0.1.1").join("bin").join("javaw.exe").display()
    );
    assert_eq!(error, expected);
    assert!(!s.store.join("prestarter-java27.json").exists(), "the Java that cannot start is forgotten");
    assert!(!s.store.join("updates").join(format!("jre-own-{}", std::process::id())).exists(), "its folder is removed");
}

#[test]
fn falls_back_to_the_java_of_the_launcher() {
    let s = Scene::new("fallback");
    let system_home = s.system_java("27.0.1.1");
    s.offer("27.0.1.1", false);
    std::env::set_var("PRETEND_SPAWN_FAILS", "1");
    s.start(false, false, true).unwrap();
    assert!(s.prestarter_log().contains("Trying the Java in"));
    assert!(s.command().starts_with(&system_home.join("bin").join("javaw.exe").display().to_string()), "{}", s.command());
}

#[test]
fn explains_why_nothing_worked() {
    eprintln!("scene: offline");
    let s = Scene::new("offline");
    eprintln!("scene: offline made");
    let error = s.start(false, false, true).unwrap_err();
    eprintln!("scene: offline error: {error}");
    assert!(error.contains("Request failed") && error.contains("Cannot use the folder"), "{error}");
    assert!(s.prestarter_log().contains("Request failed"), "the log has the reason");
    eprintln!("scene: damaged");
    let s = Scene::new("damaged");
    s.offer("27.0.1.1", true);
    let error = s.start(false, false, true).unwrap_err();
    assert!(error.contains("Checksum mismatch"), "{error}");
    eprintln!("scene: damaged done");
}

#[test]
fn fresh_reinstall_downloads_from_the_beginning() {
    let s = Scene::new("fresh");
    s.offer("27.0.1.1", true);
    assert!(s.start(false, false, true).unwrap_err().contains("Checksum mismatch"));
    let count = || fs::read_dir(&s.store).unwrap().count();
    let before = count();
    assert!(s.start(true, true, true).unwrap_err().contains("Checksum mismatch"));
    assert_eq!(count(), before);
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
fn reads_java_version_from_release_file() {
    let release = "IMPLEMENTOR=\"Whoever\"\nJAVA_VERSION=\"27.0.1.1\"\nOS_ARCH=\"x86_64\"";
    assert_eq!(system::java_release_version(release).as_deref(), Some("27.0.1.1"));
    assert_eq!(system::java_release_version("OS_ARCH=\"x86_64\""), None);
}

#[cfg(windows)]
#[test]
fn starts_with_the_java_of_the_launcher_if_java_cannot_be_installed() {
    let s = Scene::new("install-fails");
    let system_home = s.system_java("27.0.1.1");
    // The server answers, but the download is interrupted and there is no Java of ours.
    s.offer("27.0.1.1", false);
    config::pretend_interrupt("The download is incomplete");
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
    s.offer("27.0.1.1", false);
    config::pretend_interrupt("The download is incomplete");
    // The player pressed "Reinstall Java", the server does not help: the game still starts.
    s.start(true, true, true).unwrap();
    assert!(s.command().starts_with(&system_home.join("bin").join("javaw.exe").display().to_string()), "{}", s.command());
    assert!(!s.command().contains("prestarter-own-") || s.copy().is_file(), "{}", s.command());
}

#[cfg(windows)]
#[test]
fn keeps_the_installed_java_if_the_server_fails_during_reinstall() {
    let s = Scene::new("reinstall-offline");
    let home = s.our_java("27.0.1.1");
    s.start(true, true, true).unwrap();
    assert!(s.command().starts_with(&home.join("bin").join("javaw.exe").display().to_string()), "{}", s.command());
}

#[cfg(windows)]
#[test]
fn fails_once_and_never_again() {
    let mut s = Scene::new("never-ends");
    // The thread that goes on with this scene is the one that plays it from now on.
    let player = std::thread::current().id();
    let system_home = s.system_java("27.0.1.1");
    s.offer("27.0.1.1", false);
    // What the player saw: Java was installed, the launcher could not be started, over and over.
    s.refuse_starting(None);
    let error = s.start(false, false, true).unwrap_err();
    assert!(error.contains("Access is denied"), "{error}");
    assert!(!s.store.join("prestarter-java27.json").exists(), "the Java that cannot start is forgotten");

    // The next try starts the launcher with the Java of the launcher, although the server offers Java.
    // The start waits 20 seconds before it starts: long enough to look at what it did up to then.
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
    let s = Scene::new("fallback");
    let system_home = s.system_java("27.0.1.1");
    s.offer("27.0.1.1", false);
    // Java of ours cannot start the launcher; the Java of the launcher can.
    s.refuse_starting(Some(&system_home));
    s.start(false, false, true).unwrap();
    assert!(s.prestarter_log().contains("Trying the Java in"));
    assert!(s.command().contains(&format!("-jar {}", s.copy().display())), "{}", s.command());
}

