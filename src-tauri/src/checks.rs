//! Starts of the launcher, tested with a pretend server and a pretend Java.
#![allow(dead_code, unused_imports, clippy::all)]

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{config, download, install, prepare_and_launch, start_download, system};
use std::sync::Arc;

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
    /// The thread that plays this scene, and what is pretended for it.
    holder: Arc<SceneHolder>,
}

fn make_java(dir: &Path, version: &str) {
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(dir.join(java_path().trim_start_matches("jre/")), b"java").unwrap();
    fs::write(dir.join("release"), format!("IMPLEMENTOR=\"BellSoft\"\nJAVA_VERSION=\"{version}\"\nOS_ARCH=\"x86_64\"\n")).unwrap();
}

impl Scene {
    /// A scene of its own, played by the thread of the scenes.
    fn new(name: &str) -> Scene {
        let s = Scene::folders(name);
        let holder = s.holder.clone();
        // The thread of the scenes plays this scene from now on. End the previous scene first;
        // ordinary jobs must leave the scene alive until this or the next scene ends it.
        pretend(move || {
            SCENE_THREAD.with(|current| {
                if let Some(previous) = current.borrow_mut().take() {
                    previous.end_pretending();
                }
            });
            holder.pretend_here();
            SCENE_THREAD.with(|current| *current.borrow_mut() = Some(holder));
        });
        s
    }

    /// Makes the folders of the scene. `new` gives the scene its thread afterwards.
    fn folders(name: &str) -> Scene {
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
        assert!(!root.exists(), "the folder of this scene was there before this scene");
        let _ = fs::remove_dir_all(&root);
        let (store, system) = (root.join("store"), root.join("system"));
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(&system).unwrap();
        fs::write(std::env::current_exe().unwrap().parent().unwrap().join("HaswellTest.exe"), b"exe").unwrap();
        // The installed launcher is beside the game folder in a real scene as well.
        fs::write(root.join("HaswellTest.exe"), b"exe").unwrap();
        let log = store.join("logs").join("prestarter-launcher.log");
        let holder = Arc::new(SceneHolder { store: store.clone(), system: system.clone() });
        Scene { root, store, system, log, holder }
    }

    /// Whether the thread of this test plays this scene: only then do the pretend folders of this
    /// test belong to the scene, and only then can this test look at them.
    fn holds(&self) -> bool {
        config::may_touch(&self.store)
    }

    /// Java of the launcher installed on this computer, in this scene. The Java program of it.
    fn system_java(&self, version: &str) -> String {
        let home = self.system_home(version);
        // `SYSTEM` is the folder of the installed launcher, not its Java home.
        let system = self.system.clone();
        pretend(move || config::pretend_system(&system));
        java_program(&home)
    }

    /// The folder of Java of the launcher on this computer, made or not.
    fn system_home(&self, version: &str) -> PathBuf {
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
        pretend(move || config::pretend_offer(manifest, archive));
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
        pretend(move || {
            config::pretend_offer(manifest, archive);
            config::pretend_interrupt("The download is incomplete");
        });
    }

    /// Java installed earlier by this prestarter that did not start the launcher: the last start
    /// said so, and this Java is still in its folder.
    fn failed_java_of_ours(&self, version: &str) -> PathBuf {
        let home = self.our_java(version);
        fs::write(self.store.join("prestarter-own-java-failed"), sha256_of(&tar_gz(&java_path()))).unwrap();
        home
    }

    /// Our Java cannot start the launcher; the Java of the installed launcher can.
    fn the_java_of_ours_cannot_start(&self) {
        pretend(|| std::env::set_var("PRETEND_SPAWN_FAILS", "ours"));
    }

    /// Nothing can start the launcher.
    fn nothing_can_start(&self) {
        pretend(|| config::refuse_starting(None));
    }

    /// Only the first Java start fails; a restored or fallback runtime can then start.
    fn fail_next_start(&self) {
        pretend(|| std::env::set_var("PRETEND_SPAWN_FAILS", "once"));
    }

    /// The launcher cannot be started, as on the computer of the player: access is denied.
    fn the_start_is_denied(&self) {
        pretend(|| std::env::set_var("PRETEND_SPAWN_FAILS", "1"));
    }

    /// How often the pretend server was asked, in this scene.
    fn requests(&self) -> u32 {
        play(config::pretend_requests).recv_timeout(Duration::from_secs(10)).unwrap()
    }

    fn start(&self, reinstall: bool, fresh: bool, use_system: bool) -> Result<(), String> {
        eprintln!("start: preparing");
        let result = until_done(play(move || prepare_and_launch(reinstall, fresh, use_system, Duration::ZERO, &|_| {})));
        eprintln!("start: done");
        result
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

    /// The command the launcher was started with.
    fn command(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn prestarter_log(&self) -> String {
        fs::read_to_string(self.store.join("logs").join("prestarter.log")).unwrap_or_default()
    }

    fn our_folder(&self, version: &str) -> PathBuf {
        self.store.join("updates").join(format!("jre-{version}-{}", config::java_dir_suffix()))
    }

    fn copy(&self) -> PathBuf {
        self.store.join("prestarter-own-HaswellTest.exe")
    }

    /// A scene in which a start in a thread of its own never ends, as far as that start can tell:
    /// that thread stands for the thread that starts the launcher for a player.
    fn never_ending(name: &str) -> NeverEnding {
        let s = Scene::folders(name);
        let holder = s.holder.clone();
        let (begun, began) = std::sync::mpsc::channel::<Result<(), String>>();
        let (done, done_with) = std::sync::mpsc::channel::<Result<(), String>>();
        // Detached: the next scene ends its start, and then the thread ends as well.
        let _ = std::thread::spawn(move || {
            SCENE_THREAD.with(|current| *current.borrow_mut() = Some(holder.clone()));
            holder.pretend_here();
            let _ = begun.send(if config::in_pretend() { Ok(()) } else { Err("No scene could be begun".to_string()) });
            let result = prepare_and_launch(false, false, true, Duration::ZERO, &|_| {}).map_err(|e| format!("{e:#}"));
            holder.end_pretending();
            let _ = done.send(result);
            SCENE_THREAD.with(|current| *current.borrow_mut() = None);
        });
        began.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        NeverEnding { scene: s, done: done_with }
    }
}

/// A start in the thread of its scene. It must end in a few seconds: a start that waits
/// for ever fails its test with a plain sentence instead of stopping all the tests after it.
struct Start {
    done: std::sync::mpsc::Receiver<Result<(), String>>,
}

impl Start {
    fn wait(self) -> Result<(), String> {
        match self.done.recv_timeout(Duration::from_secs(25)) {
            Ok(result) => result,
            Err(_) => {
                eprintln!("start: WAITS FOR EVER");
                Err("The start never ended".to_string())
            }
        }
    }
}

/// The answer of a start in the thread of its scene. It must come in a few seconds: a start that
/// waits for ever fails its test with a plain sentence instead of stopping all the tests after it.
fn until_done(started: std::sync::mpsc::Receiver<anyhow::Result<()>>) -> Result<(), String> {
    match started.recv_timeout(Duration::from_secs(25)) {
        Ok(result) => result.map_err(|e| format!("{e:#}")),
        Err(_) => {
            eprintln!("start: WAITS FOR EVER");
            Err("The start never ended".to_string())
        }
    }
}

/// What is pretended for the scene of a test, in the thread that plays the scene. There is at
/// most one scene at a time in all the checks; every test that asks for a scene has to wait for it.
struct SceneHolder {
    store: PathBuf,
    system: PathBuf,
}

impl SceneHolder {
    /// Everything that is pretended for the scene, in the thread that plays it.
    fn pretend_here(&self) {
        // What comes back never holds anything: the pretend folders belong to this thread alone.
        let _guard = config::pretend(&self.store, &self.system);
        assert!(config::in_pretend(), "another scene was not ended before this one");
        // A new scene starts allowed; individual tests opt into a refused start.
        system::pretend_no_free_space(std::thread::current().id());
        config::pretend_system(&self.system);
        config::pretend_urls(&[&config::pretend_address()]);
        system::forget_boxes();
    }

    /// Ends what is pretended for this scene, in the thread that plays it.
    fn end_pretending(&self) {
        system::pretend_free_space(None);
        config::pretend_end();
    }
}

thread_local! {
    /// The scene of this thread, if this thread is the one that plays a scene.
    static SCENE_THREAD: std::cell::RefCell<Option<Arc<SceneHolder>>> = const { std::cell::RefCell::new(None) };
}

/// The checks run in threads of their own, side by side, one test in each. The scenes have one
/// thread, like the threads that start the launcher for a player: `work` is done there, where
/// the pretend folders of the scene belong to the thread itself and to no other.
fn play<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> std::sync::mpsc::Receiver<T> {
    type Job = Box<dyn FnOnce() + Send>;
    static JOBS: std::sync::OnceLock<std::sync::mpsc::Sender<Job>> = std::sync::OnceLock::new();
    let jobs = JOBS.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::channel::<Job>();
        let _ = std::thread::spawn(move || {
            for job in receive {
                job();
            }
        });
        send
    });
    let (send, receive) = std::sync::mpsc::channel::<T>();
    let _ = jobs.send(Box::new(move || {
        // A scene belongs to this thread until a scene is ended explicitly. In particular,
        // do not end it after every job: setup, a start and the next setup are separate jobs.
        let result = work();
        let _ = send.send(result);
    }));
    receive
}

/// What is pretended for the scene of this test, done in the thread of that scene.
fn pretend(work: impl FnOnce() + Send + 'static) {
    play(work).recv_timeout(Duration::from_secs(10)).expect("the scene of this test does not answer");
}

/// A scene whose start never ends, until the next scene begins.
struct NeverEnding {
    scene: Scene,
    done: std::sync::mpsc::Receiver<Result<(), String>>,
}

impl NeverEnding {
    /// The log of the prestarter, once it holds `wanted`, at most for `seconds`.
    fn log_until(&self, wanted: &str, seconds: u64) -> String {
        let until = Instant::now() + Duration::from_secs(seconds);
        loop {
            let log = self.scene.prestarter_log();
            if log.contains(wanted) || Instant::now() > until {
                return log;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The next scene. It ends the start at once, and that start was ended.
    fn next_scene(self, name: &str) -> Scene {
        let t = Scene::new(name);
        match self.done.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            other => panic!("the launcher did not start: {other:?}"),
        }
        t
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        // End only this scene. An older Scene can be dropped after a newer one was shadowed;
        // in that case it must not end the newer scene.
        let holder = self.holder.clone();
        let _ = play(move || {
            SCENE_THREAD.with(|current| {
                let mut current = current.borrow_mut();
                let active = current.as_ref().is_some_and(|active| Arc::ptr_eq(active, &holder));
                if active {
                    current.take();
                    holder.end_pretending();
                }
            });
        })
        .recv_timeout(Duration::from_secs(1));
        let _ = fs::remove_dir_all(&self.root);
        let _ = fs::remove_file(std::env::current_exe().unwrap().parent().unwrap().join("HaswellTest.exe"));
        let _ = fs::remove_file(self.root.join("HaswellTest.exe"));
    }
}

#[test]
fn installs_java_from_the_server_and_starts_it() {
    let s = Scene::new("first");
    let home = s.system_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    s.start(false, false, false).unwrap();
    assert!(s.our_folder("27.0.1.1").join("bin").is_dir());
    assert!(s.command().contains("jre-27.0.1.1-") && s.command().contains("-Dlauncher.noJavaCheck=true") && s.command().contains("-jar"), "{}", s.command());
    assert!(!s.command().contains("prestarter-own-"), "no copy without an installed launcher: {}", s.command());
    assert!(s.system.join("updates").join(format!("jre-27.0.0.1-{}/bin", config::java_dir_suffix())).is_dir(), "the Java of the launcher is not touched");
}

#[test]
fn keeps_all_logs_and_previous_output_in_the_logs_folder() {
    let s = Scene::new("logs");
    s.offer("27.0.1.1", false);
    s.start(false, false, false).unwrap();
    assert!(s.log.starts_with(s.store.join("logs")));
    assert!(!s.store.join("prestarter-launcher.log").exists());

    let store = s.store.clone();
    pretend(move || system::log(&store, "report in the logs folder"));
    assert!(s.store.join("logs/prestarter.log").is_file());
    assert!(!s.store.join("prestarter.log").exists());

    s.start(false, false, false).unwrap();
    let previous = s.store.join("logs/prestarter-launcher.previous.log");
    assert!(previous.is_file(), "the preceding launcher output is kept");
    assert!(fs::read_to_string(&previous).unwrap().contains("jre-27"));

    s.start(false, false, false).unwrap();
    assert!(s.store.join("logs/prestarter-launcher.previous-2.log").is_file(), "older output is not overwritten");
    assert!(previous.is_file());
}

#[test]
fn moves_legacy_logs_into_the_logs_folder_without_overwriting() {
    let s = Scene::new("legacy-logs");
    fs::create_dir_all(s.store.join("logs")).unwrap();
    fs::write(s.store.join("logs/prestarter.log"), "new prestarter").unwrap();
    fs::write(s.store.join("prestarter.log"), "old prestarter").unwrap();
    fs::write(s.store.join("prestarter-launcher.log"), "old launcher").unwrap();
    fs::write(s.store.join("prestarter-launcher.previous.log"), "old previous").unwrap();
    let store = s.store.clone();
    pretend(move || system::prepare_logs(&store));

    assert_eq!(fs::read_to_string(s.store.join("logs/prestarter.log")).unwrap(), "new prestarter");
    assert_eq!(fs::read_to_string(s.store.join("logs/prestarter.legacy-1.log")).unwrap(), "old prestarter");
    assert_eq!(fs::read_to_string(s.store.join("logs/prestarter-launcher.log")).unwrap(), "old launcher");
    assert_eq!(fs::read_to_string(s.store.join("logs/prestarter-launcher.previous.log")).unwrap(), "old previous");
    assert!(!s.store.join("prestarter.log").exists());
    assert!(!s.store.join("prestarter-launcher.log").exists());
    assert!(!s.store.join("prestarter-launcher.previous.log").exists());
}

#[test]
fn starts_with_java_of_the_installed_launcher_if_server_is_unreachable() {
    let s = Scene::new("offline-system");
    let home = s.system_java("27.0.1.1");
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&home), "{}", s.command());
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
    let _ = s.system_java("27.0.1.1");
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&s.program(&s.our_folder("27.0.1.1"))), "{}", s.command());
    assert!(s.system.join("updates").join(format!("jre-27.0.1.1-{}/bin", config::java_dir_suffix())).is_dir(), "the Java of the launcher is untouched");
}

#[test]
fn uses_our_java_first_and_keeps_server_updates() {
    let s = Scene::new("ours");
    s.system_java("27.0.1.1");
    let home = s.our_java("27.0.1.1");
    s.offer("27.0.1.1", false);
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert_eq!(s.requests(), 1);

    // Newer Java of the server: the Java of the launcher is the one of the server already, nothing is
    // installed for this player, and the Java of this prestarter that lies in the folder of the game stays.
    let s = Scene::new("ours-same");
    let _ = s.system_java("27.0.1.1");
    s.our_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    // The Java of the launcher is the one of the server already: nothing is installed for this player,
    // and the Java of this prestarter that lies in the folder of the game is left alone.
    s.start(false, false, true).unwrap();
    assert!(s.our_folder("27.0.0.1").join("bin").is_dir());

    // Without the Java of the launcher a newer Java of the server replaces ours.
    let s = Scene::new("ours-replaced");
    let system_home = s.system_java("27.0.0.1");
    assert!(!s.holds(), "the pretend folders of this test are its own as long as the thread of the scenes plays them");
    s.our_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    s.start(false, false, true).unwrap();
    assert!(s.our_folder("27.0.1.1").join("bin").is_dir());
    assert!(!s.store.join("updates").join(format!("jre-27.0.0.1-{}", config::java_dir_suffix())).exists(), "the old Java of ours is gone, nobody deleted it by hand");
    assert!(s.system.join("updates").join(format!("jre-27.0.0.1-{}/bin", config::java_dir_suffix())).is_dir());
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
fn existing_java_keeps_the_installed_launcher_copy_context() {
    let s = Scene::new("existing-copy-context");
    let home = s.stray_java("27.0.1.1");
    s.system_java("27.0.0.1");
    // A damaged archive makes an attempted download visible. The existing runtime must be
    // reused with the same launcher-copy context as every other start.
    s.offer("27.0.1.1", true);

    s.start(false, false, true).unwrap();

    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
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
    // The server answers with a Java that starts the launcher everywhere else, but here it does not start.
    s.system_java("27.0.1.1");
    s.offer("27.0.1.1", false);
    s.the_start_is_denied();
    let error = s.start(false, false, true).unwrap_err();
    let expected = format!("Cannot start the launcher: Cannot start {}: Access is denied", s.program(&s.our_folder("27.0.1.1")));
    assert_eq!(error, expected);
    assert!(!s.store.join("prestarter-java27.json").exists(), "the Java that cannot start is forgotten");
    assert!(!s.our_folder("27.0.1.1").exists(), "the failed direct runtime is removed as well");
    let copy_name = format!("jre-own-{}", std::process::id());
    assert!(!s.store.join(&copy_name).exists(), "no second runtime is created in the game folder");
    assert!(!s.store.join("updates").join(copy_name).exists(), "no second runtime is created in updates");
}

#[test]
fn cleanup_preserves_java_without_our_manifest() {
    let s = Scene::new("cleanup-without-manifest");
    let stray = s.stray_java("27.0.1.1");
    let target = stray.clone();
    let store = s.store.clone();
    pretend(move || crate::runner::remove_java_in_use(&store, &target));
    assert!(stray.join("bin").is_dir(), "a runtime without our manifest is not ours to delete");
    assert!(!s.store.join("prestarter-java27.json").exists());
}

#[cfg(unix)]
#[test]
fn cleanup_does_not_remove_java_through_a_symlinked_updates_folder() {
    let s = Scene::new("cleanup-updates-link");
    let owned = s.our_java("27.0.1.1");
    let updates = s.store.join("updates");
    let external = s.root.join("external-updates");
    fs::rename(&updates, &external).unwrap();
    std::os::unix::fs::symlink(&external, &updates).unwrap();
    let external_runtime = external.join(owned.file_name().unwrap());

    // The manifest deliberately names the lexical path `store/updates/<runtime>`. Following its
    // intermediate symlink must not turn that path into permission to delete external Java.
    let target = s.our_folder("27.0.1.1");
    let store = s.store.clone();
    pretend(move || crate::runner::remove_java_in_use(&store, &target));

    assert!(external_runtime.join("bin").is_dir(), "the external runtime must be preserved");
    assert!(s.store.join("prestarter-java27.json").is_file(), "the ownership record must be preserved");
}

#[test]
fn cleanup_only_removes_the_java_named_by_our_manifest() {
    let s = Scene::new("cleanup-manifest-owner");
    let owned = s.our_java("27.0.0.1");
    let other = s.our_java("27.0.1.1");

    // The manifest names another version: the older runtime must survive, with its manifest.
    let target = owned.clone();
    let store = s.store.clone();
    pretend(move || crate::runner::remove_java_in_use(&store, &target));
    assert!(owned.join("bin").is_dir(), "a different Java version is not ours to delete");
    assert!(s.store.join("prestarter-java27.json").is_file());

    // The matching installation is removed and its manifest is forgotten as well.
    let target = other.clone();
    let store = s.store.clone();
    pretend(move || crate::runner::remove_java_in_use(&store, &target));
    assert!(!other.exists(), "the failed installation is removed");
    assert!(owned.join("bin").is_dir(), "cleanup does not remove an older runtime either");
    assert!(!s.store.join("prestarter-java27.json").exists());
}

#[test]
fn falls_back_to_the_java_of_the_launcher() {
    // Every test has a folder of its own, so that the log of one is never the log of another.
    let s = Scene::new("fallback-first");
    // The Java of the launcher is another one: the Java of the server is installed, cannot start the
    // launcher, and the game is started with the Java of the launcher instead.
    let system_home = s.system_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    s.the_java_of_ours_cannot_start();
    s.start(false, false, true).unwrap();
    assert!(s.prestarter_log().contains("Trying the Java in"));
    assert!(s.command().starts_with(&system_home), "{}", s.command());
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
    // New copies live beside updates, while older copies may still be inside it.
    fs::create_dir_all(updates.join("jre-own-2/bin")).unwrap();
    fs::create_dir_all(s.store.join("jre-own-3/bin")).unwrap();
    fs::create_dir_all(s.store.join(format!("jre-own-{}/bin", std::process::id()))).unwrap();
    fs::create_dir_all(s.store.join("prestarter-tmp-7/unpacked")).unwrap();
    fs::create_dir_all(s.store.join("prestarter-replaced-7")).unwrap();
    let store = s.store.clone();
    pretend(move || {
        install::remove_temp_folders(&store);
        crate::runner::remove_java_copies(&store);
    });
    assert!(updates.join(format!("jre-27.0.1.1-{}/bin", config::java_dir_suffix())).is_dir());
    assert!(!updates.join("jre-own-2").exists());
    assert!(!s.store.join("jre-own-3").exists());
    assert!(s.store.join(format!("jre-own-{}", std::process::id())).exists());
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
    assert!(s.command().starts_with(&system_home), "{}", s.command());
    assert!(s.command().contains("-Dprestarter.ownJavaFailed=true"), "{}", s.command());
    assert!(ours.join("bin").is_dir());
    assert!(s.store.join("prestarter-own-java-failed").is_file(), "the fallback must keep the repair request");
    assert!(s.prestarter_log().contains("Trying the Java in"), "{}", s.prestarter_log());
}

#[test]
fn successful_reinstall_forgets_the_previous_failure() {
    let s = Scene::new("reinstall-after-failure");
    let home = s.failed_java_of_ours("27.0.1.1");
    s.offer("27.0.1.1", false);

    // There is no system fallback here: the failed owned runtime is downloaded again and
    // this time it starts. The old marker must not make the next start distrust it.
    s.start(false, false, false).unwrap();
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(s.command().contains("-Dprestarter.ownJavaFailed=true"), "{}", s.command());
    assert!(!s.store.join("prestarter-own-java-failed").exists(), "a successful owned start clears the stale marker");
}

#[test]
fn failure_of_an_older_java_does_not_override_a_new_installation() {
    let s = Scene::new("stale-failure-new-installation");
    let _old = s.failed_java_of_ours("27.0.0.1");
    let current = s.our_java("27.0.1.1");
    let system_program = s.system_java("27.0.2");
    // The current manifest belongs to a newer installation, while the marker describes another
    // archive. It must not make the current installation look failed or force the system fallback.
    fs::write(
        s.store.join("prestarter-own-java-failed"),
        sha256_of(&tar_gz("jre/bin/other")),
    )
    .unwrap();
    s.offer("27.0.1.1", false);

    s.start(false, false, true).unwrap();

    assert!(s.command().starts_with(&s.program(&current)), "{}", s.command());
    assert!(!s.command().starts_with(&system_program), "{}", s.command());
    assert!(
        !s.store.join("prestarter-own-java-failed").exists(),
        "the successful current installation clears the stale marker"
    );
}

#[test]
fn read_only_success_keeps_the_failure_of_a_different_owned_java() {
    let s = Scene::new("existing-after-failure");
    let failed = s.failed_java_of_ours("27.0.0.1");
    let existing = s.stray_java("27.0.1.1");
    let marker = s.store.join("prestarter-own-java-failed");
    let marker_contents = fs::read(&marker).unwrap();
    let manifest = s.store.join("prestarter-java27.json");
    let manifest_contents = fs::read(&manifest).unwrap();
    s.offer("27.0.1.1", true);

    // The server offers the existing read-only Java, not the older failed installation. Starting
    // that foreign runtime successfully must not declare the old owned Java healthy again.
    s.start(false, false, false).unwrap();
    assert!(s.command().starts_with(&s.program(&existing)), "{}", s.command());
    assert_eq!(fs::read(&marker).unwrap(), marker_contents);
    assert!(failed.join("bin").is_dir(), "the failed owned runtime is not adopted by this fallback");
    assert!(existing.join("bin").is_dir(), "the read-only runtime must survive");
    assert_eq!(fs::read(&manifest).unwrap(), manifest_contents, "the read-only Java must not replace the old manifest");
}

#[test]
fn failed_owned_runtime_from_read_only_reuse_is_repaired() {
    let s = Scene::new("owned-existing-failure");
    let home = s.our_java("27.0.1.1");
    let manifest_path = s.store.join("prestarter-java27.json");
    let mut manifest: download::Manifest =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    // Make the server offer look different from the manifest so that discovery chooses the
    // existing runtime through the read-only reuse branch instead of the normal install branch.
    manifest.sha256 = "0".repeat(64);
    fs::write(&manifest_path, serde_json::to_string(&manifest).unwrap()).unwrap();
    s.offer("27.0.1.1", true);
    s.the_java_of_ours_cannot_start();

    let error = s.start(false, false, false).unwrap_err();
    assert!(error.contains("Cannot start"), "{error}");
    assert!(s.store.join("prestarter-own-java-failed").is_file(), "the owned failure must be remembered");
    assert!(!home.exists(), "the failed owned runtime must not be reused again");
    assert!(!manifest_path.exists(), "the failed ownership record must not hide the next download");
}

#[test]
fn every_check_has_a_scene_of_its_own() {
    // The pretend folders belong to the thread that plays the scene, never to a test that only looks.
    let s = Scene::new("own-scene");
    assert!(!config::in_pretend() && !config::same_thread());
    assert!(!config::may_touch(&s.store) && !config::may_touch(&s.system));
    assert!(s.store.is_dir() && s.system.is_dir());
    let holder = s.holder.clone();
    pretend(move || {
        assert!(config::in_pretend() && config::same_thread());
        assert!(config::may_touch(&holder.store) && !config::may_touch(&holder.system));
    });
}

#[test]
fn standalone_uses_existing_java_when_the_server_is_unreachable() {
    let s = Scene::new("standalone-existing");
    // No manifest and no Java of an installed launcher: this is Java already on disk, not an
    // installation that this Prestarter may delete or replace.
    let home = s.stray_java("27.0.0.1");
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(home.join("bin").is_dir(), "the existing Java is not removed");
    assert!(!s.store.join("prestarter-java27.json").exists(), "no installation manifest is invented");
}

#[test]
fn uses_a_complete_legacy_java_copy_without_downloading_again() {
    let s = Scene::new("existing-legacy");
    let home = s.store.join("jre-own-11236");
    make_java(&home, "27.0.1.1");

    // There is deliberately no server answer and no Prestarter manifest. The existing runtime
    // must be enough; a download would be a regression.
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(home.join("bin").is_dir(), "the existing Java is not removed");
    assert!(!s.store.join("prestarter-java27.json").exists(), "no ownership manifest is invented");
    assert!(!s.prestarter_log().contains("Checksum"), "{}", s.prestarter_log());
}

#[test]
fn fallback_to_remembered_macos_java_uses_its_actual_home() {
    let s = Scene::new("remembered-macos-fallback");
    let system_home = s.system_java("27.0.0.1");
    let root = s.our_folder("27.0.1.1");
    let home = root.join("Contents").join("Home");
    let executable = crate::runner::java_executable_file(&home);
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::write(&executable, b"java").unwrap();
    fs::write(home.join("release"), "JAVA_VERSION=\"27.0.1.1\"\n").unwrap();
    // `installed` rejects this interrupted installation, while `remembered` still knows its
    // manifest and root. The fallback must find Contents/Home rather than root/bin.
    fs::write(home.join("prestarter-unfinished"), b"").unwrap();
    let manifest = download::Manifest {
        version: "27.0.1.1".into(),
        filename: "jre-27.0.1.1.tar.gz".into(),
        size: 1,
        sha256: "0".repeat(64),
    };
    fs::write(
        s.store.join(install::CURRENT_FILE),
        serde_json::to_string(&manifest).unwrap(),
    )
    .unwrap();
    s.the_java_of_ours_cannot_start();

    // The system Java fails first. The remembered owned runtime must then be launched from
    // Contents/Home/bin, not from the installation root's nonexistent bin directory.
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(s.command().contains("Contents"), "{}", s.command());
    assert!(!s.command().starts_with(&system_home), "{}", s.command());
}

#[test]
fn reuses_a_legacy_java_without_release_metadata() {
    let s = Scene::new("existing-legacy-no-release");
    let home = s.store.join("jre-own-3");
    make_java(&home, "27.0.1.1");
    fs::remove_file(home.join("release")).unwrap();

    // Cleanup runs before fallback discovery. This older runtime must survive cleanup and be
    // usable offline instead of being mistaken for an incomplete temporary copy.
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(home.join("bin").is_dir(), "the read-only runtime must survive");
}

#[test]
fn failed_new_java_keeps_the_previous_owned_runtime() {
    let s = Scene::new("failed-new-keeps-previous");
    let previous = s.our_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    s.nothing_can_start();

    let error = s.start(false, false, false).unwrap_err();
    assert!(error.contains("Cannot start"), "{error}");
    assert!(previous.join("bin").is_dir(), "a failed update must not destroy the previous owned runtime");
}

#[test]
fn failed_new_java_falls_back_to_restored_previous() {
    let s = Scene::new("failed-new-fallback");
    let previous = s.our_java("27.0.0.1");
    s.offer("27.0.1.1", false);
    s.fail_next_start();

    s.start(false, false, false).unwrap();

    assert!(s.command().starts_with(&s.program(&previous)), "{}", s.command());
    assert!(previous.join("bin").is_dir(), "the restored runtime must remain installed");
    let manifest = fs::read_to_string(s.store.join("prestarter-java27.json")).unwrap();
    assert!(manifest.contains("27.0.0.1"), "the old manifest must be restored: {manifest}");
    assert!(!s.store.join("prestarter-own-java-failed").exists());
}

#[test]
fn failed_same_directory_reinstall_can_launch_restored_previous() {
    let s = Scene::new("failed-same-directory-fallback");
    let previous = s.our_java("27.0.1.1");
    s.offer("27.0.1.1+5", false);
    s.fail_next_start();

    s.start(true, false, false).unwrap();

    assert!(s.command().contains("-jar"), "the restored runtime must actually start: {}", s.command());
    assert!(previous.join("bin").is_dir());
    let manifest = fs::read_to_string(s.store.join("prestarter-java27.json")).unwrap();
    assert!(!manifest.contains("+5"), "the failed build must not remain in the manifest: {manifest}");
    assert!(!s.store.join("prestarter-own-java-failed").exists());
}

#[test]
fn failed_same_directory_reinstall_restores_previous_manifest() {
    let s = Scene::new("failed-reinstall-keeps-previous");
    let previous = s.our_java("27.0.1.1");
    s.offer("27.0.1.1+5", false);
    s.nothing_can_start();

    let error = s.start(true, false, false).unwrap_err();
    assert!(error.contains("Cannot start"), "{error}");
    assert!(previous.join("bin").is_dir(), "the same-directory predecessor must be restored");
    let manifest = fs::read_to_string(s.store.join("prestarter-java27.json")).unwrap();
    assert!(!manifest.contains("+5"), "the failed build must not replace the old manifest: {manifest}");
}

#[test]
fn failed_update_keeps_the_installed_manifest() {
    let s = Scene::new("failed-update-keeps-manifest");
    let home = s.our_java("27.0.0.1");
    let manifest_path = s.store.join(install::CURRENT_FILE);
    let before = fs::read(&manifest_path).unwrap();
    // The checksum belongs to the newly offered archive. It is not evidence that the
    // previously installed runtime or its ownership record is damaged.
    s.offer("27.0.1.1", true);

    s.start(false, false, false).unwrap();

    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(home.join("bin").is_dir());
    assert_eq!(fs::read(&manifest_path).unwrap(), before, "a failed update must not invalidate the current installation");
}

#[test]
fn failed_owned_java_is_not_reused_without_system_fallback() {
    let s = Scene::new("failed-owned-no-system");
    let home = s.failed_java_of_ours("27.0.1.1");
    // The archive is damaged, so reusing the remembered runtime would incorrectly hide
    // the failure. A new download must be attempted instead of trusting the old folder.
    s.offer("27.0.1.1", true);

    let error = s.start(false, false, false).unwrap_err();
    assert!(error.contains("Checksum"), "{error}");
    assert!(home.join("bin").is_dir(), "a failed download must not delete the old runtime");
    assert!(s.store.join("prestarter-own-java-failed").is_file(), "the failure marker is preserved");
    assert!(s.command().is_empty(), "the failed runtime was not launched: {}", s.command());
}

#[test]
fn reuses_matching_java_in_updates_even_with_a_build_suffix() {
    let s = Scene::new("existing-updates");
    let home = s.stray_java("27.0.1.1");
    // The release file says 27.0.1.1, while the server tag includes +5. A damaged archive makes
    // any attempted download visible instead of silently passing the test.
    s.offer("27.0.1.1+5", true);
    s.start(false, false, false).unwrap();
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(home.join("bin").is_dir(), "the existing Java is not replaced");
    assert!(!s.store.join("prestarter-java27.json").exists(), "the stray Java is not adopted");
    assert!(!s.prestarter_log().contains("Checksum"), "{}", s.prestarter_log());
}

#[test]
fn failed_read_only_existing_java_uses_fallback_without_deleting_it() {
    let s = Scene::new("existing-fallback");
    let current = s.our_java("27.0.0.1");
    let existing = s.stray_java("27.0.1.1");
    let system_home = s.system_java("27.0.2");
    // A damaged archive makes an attempted download visible. The existing Java is selected from
    // updates first, then fails; the installed Java must be tried without adopting or deleting it.
    s.offer("27.0.1.1", true);
    s.the_java_of_ours_cannot_start();

    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&s.program(&current)), "{}", s.command());
    assert!(existing.join("bin").is_dir(), "the read-only runtime must survive");
    assert!(Path::new(system_home.as_str()).is_file(), "the launcher Java must survive");
    assert!(!s.store.join("prestarter-own-java-failed").exists(), "a foreign runtime is not adopted as ours");
    assert!(!s.prestarter_log().contains("Checksum"), "{}", s.prestarter_log());
}

#[test]
fn reuses_matching_java_in_updates_when_the_manifest_has_another_checksum() {
    let s = Scene::new("existing-updates-manifest-checksum");
    let home = s.our_java("27.0.1.1");
    let manifest_path = s.store.join("prestarter-java27.json");
    let mut manifest: download::Manifest =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    // The server can publish the same Java version with a new archive checksum. The unpacked
    // runtime is still the one requested by the player; a download would be a regression.
    manifest.sha256 = "0".repeat(64);
    fs::write(&manifest_path, serde_json::to_string(&manifest).unwrap()).unwrap();
    s.offer("27.0.1.1", true);

    s.start(false, false, false).unwrap();
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(home.join("bin").is_dir(), "the existing Java is not replaced");
    assert!(!s.prestarter_log().contains("Checksum"), "{}", s.prestarter_log());
    assert!(manifest_path.is_file(), "the existing manifest is not rewritten");
}

#[test]
fn reuses_matching_java_in_updates_when_the_manifest_names_an_older_java() {
    let s = Scene::new("existing-updates-manifest-older");
    let old = s.our_java("27.0.0.1");
    let home = s.stray_java("27.0.1.1");
    // The manifest belongs to an older installation, but the requested runtime is already in
    // updates. A damaged archive makes any attempted download visible instead of passing silently.
    s.offer("27.0.1.1", true);

    s.start(false, false, false).unwrap();
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(home.join("bin").is_dir(), "the existing Java is not replaced");
    assert!(old.join("bin").is_dir(), "the older Java is not removed");
    assert!(!s.prestarter_log().contains("Checksum"), "{}", s.prestarter_log());
    let manifest: download::Manifest =
        serde_json::from_str(&fs::read_to_string(s.store.join("prestarter-java27.json")).unwrap()).unwrap();
    assert_eq!(manifest.version, "27.0.0.1", "the stray Java is not adopted");
}

#[test]
fn installs_a_newer_server_java_instead_of_reusing_an_older_updates_java() {
    let s = Scene::new("existing-updates-newer-server");
    let _old = s.our_java("27.0.0.1");
    s.offer("27.0.2", false);

    s.start(false, false, false).unwrap();
    let home = s.our_folder("27.0.2");
    assert!(home.join("bin").is_dir(), "the newer server Java is installed");
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
    assert!(!s.prestarter_log().contains("Checksum"), "{}", s.prestarter_log());
}

#[test]
fn does_not_use_legacy_java_instead_of_a_newer_server_update() {
    let s = Scene::new("existing-newer-server");
    let system_home = s.system_java("27.0.1.1");
    let legacy = s.store.join("jre-own-11236");
    make_java(&legacy, "27.0.1.1");
    // The old runtime must not bypass the server's newer offer. The damaged archive makes an
    // attempted update visible even though the system Java remains available as a fallback.
    s.offer("27.0.2", true);
    s.start(false, false, true).unwrap();
    assert!(s.command().starts_with(&system_home), "{}", s.command());
    assert!(s.prestarter_log().contains("Checksum"), "{}", s.prestarter_log());
    assert!(legacy.join("bin").is_dir(), "the old runtime is not replaced");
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
    assert!(s.command().starts_with(&system_home), "{}", s.command());

    // The player asked for the Java of the installed launcher: the launcher starts with it at once.
    let _ = fs::remove_file(&s.log);
    let wanted = system_home.clone();
    until_done(play(move || crate::launch_only_installed_java(Duration::ZERO, &|_| {}))).unwrap();
    assert!(s.command().starts_with(&wanted), "{}", s.command());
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
    let system_home = s.system_home("27.0.0.1");
    // The server answers with another Java, but the download is interrupted and there is no Java of ours.
    s.offer_breaking_off("27.0.1.1");
    s.start(false, false, true).unwrap();
    assert!(s.prestarter_log().contains("Trying the Java in"), "{}", s.prestarter_log());
    assert!(s.command().starts_with(&java_program(&system_home)), "{}", s.command());
}

#[cfg(windows)]
#[test]
fn reinstall_uses_the_java_of_the_launcher_if_nothing_else_works() {
    let s = Scene::new("reinstall-fails");
    let system_home = s.system_home("27.0.1.1");
    s.our_java("27.0.0.1");
    s.offer_breaking_off("27.0.1.1");
    // The player pressed "Reinstall Java", the server does not help: the game still starts,
    // with the Java of the launcher, and the Java of the launcher itself is still there.
    s.start(true, true, true).unwrap();
    assert!(system_home.join("bin").is_dir(), "the Java of the launcher is never replaced");
    assert!(s.command().contains(&java_program(&system_home)), "{}", s.command());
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
    assert!(s.command().starts_with(&s.program(&home)), "{}", s.command());
}

#[cfg(windows)]
#[test]
fn fails_once_and_never_again() {
    // The first start cannot use any Java and forgets the Java that it installed.
    let s = Scene::new("never-ends");
    let _ = s.system_home("27.0.0.1");
    s.offer("27.0.1.1", false);
    s.nothing_can_start();
    let error = s.start(false, false, true).unwrap_err();
    assert!(error.contains("Access is denied"), "{error}");
    assert!(!s.store.join("prestarter-java27.json").exists(), "the Java that cannot start is forgotten");
    drop(s);

    // The next scene is a fresh start. It must not inherit a wait or a failure from the first one.
    let t = Scene::new("after");
    let _ = t.system_home("27.0.0.1");
    t.offer("27.0.1.1", false);
    t.the_java_of_ours_cannot_start();
    t.start(false, false, true).unwrap();
    let command = t.command();
    assert!(command.contains(&format!("-jar {}", t.copy().display())), "{command}");
}

#[cfg(windows)]
#[test]
fn failed_java_is_forgotten_and_the_launcher_still_starts() {
    let s = Scene::new("fallback-nostart");
    // The Java of the launcher is another one, and the server offers a third: that one is installed,
    // cannot start the launcher, and the game starts with the Java of the launcher.
    let _ = s.system_home("27.0.0.1");
    s.offer("27.0.1.1", false);
    // Java of ours cannot start the launcher; the Java of the launcher can.
    s.the_java_of_ours_cannot_start();
    s.start(false, false, true).unwrap();
    assert!(s.prestarter_log().contains("Trying the Java in"));
    assert!(s.command().contains(&format!("-jar {}", s.copy().display())), "{}", s.command());
}

