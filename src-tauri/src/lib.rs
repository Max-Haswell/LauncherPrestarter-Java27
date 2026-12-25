mod config;
mod download;
mod install;
mod runner;
mod system;
#[cfg(test)]
mod checks;

use anyhow::Result;
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::{
    config::{java_urls, platform, store_dir, PUBLIC_KEY},
    download::fetch_manifest,
    runner::{check_launcher_attached, remove_java_copies, spawn_launcher, LOG_FILE},
};

static BUSY: AtomicBool = AtomicBool::new(false);

/// The window stays at least this long so that the player can switch the language.
const MIN_WINDOW_TIME: Duration = Duration::from_secs(3);

/// The message when no Java could start the launcher.
const NOT_STARTED: &str = "Cannot start the launcher";

/// The window asks for a start. `use_system` is kept for the window of older versions, which still
/// passes it: the Java of an installed launcher is always the last way out.
#[tauri::command]
fn start_download(
    app_handle: tauri::AppHandle,
    reinstall: bool,
    fresh: bool,
    use_system: Option<bool>,
) -> Result<(), String> {
    #[cfg(not(test))]
    return begin_start(app_handle, reinstall, fresh, use_system);
    // The checks have no window to start it for.
    #[cfg(test)]
    {
        let _ = app_handle;
        Ok(())
    }
}

/// Prepare Java and start the launcher for the window.
#[cfg(not(test))]
fn begin_start(app_handle: tauri::AppHandle, reinstall: bool, fresh: bool, use_system: Option<bool>) -> Result<(), String> {
    let use_system = use_system.unwrap_or(true);
    if BUSY.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    std::thread::spawn(move || {
        let report = |step| {
            let _ = match step {
                Step::Download(downloaded, total) => {
                    app_handle.emit("download-progress", ProgressEvent { downloaded, total })
                }
                Step::Extract(processed, total) => {
                    app_handle.emit("extract-progress", ExtractEvent { processed, total })
                }
                Step::Running => app_handle.emit("running", ()),
            };
        };
        match prepare_and_launch(reinstall, fresh, use_system, MIN_WINDOW_TIME, &report) {
            // Exit at once: a launcher update cannot overwrite this file while it is running.
            // The launcher itself runs from a copy of this file.
            Ok(()) => std::process::exit(0),
            Err(e) => {
                BUSY.store(false, Ordering::SeqCst);
                let _ = app_handle.emit("error", format!("{e:#}"));
            }
        }
    });
    Ok(())
}

enum Step {
    Download(u64, u64),
    Extract(u64, u64),
    Running,
}

/// Update Java if needed and start the launcher, not earlier than `min_time` from now.
/// `reinstall` downloads Java again even if the installed one looks fine.
/// `fresh` starts that download from the beginning.
/// `use_system` false ignores the Java of an installed launcher: the checks try that too.
/// `min_time` is how long the window stays; the checks do not wait for it.
fn prepare_and_launch(
    reinstall: bool,
    fresh: bool,
    use_system: bool,
    min_time: Duration,
    report: &dyn Fn(Step),
) -> Result<()> {
    // One start after another: the checks run in one process.
    let _turn = one_at_a_time();
    let store = store_dir()?;
    let result = update_and_spawn(&store, reinstall, fresh, use_system, min_time, report);
    if let Err(e) = &result {
        // The folder may not exist yet, or cannot be used: say so.
        let context = format!("Cannot use the folder {}", store.display());
        system::log(&store, &format!("{e:#}"));
        return Err(anyhow::Error::msg(format!("{context}: {e:#}")));
    }
    result
}

#[cfg(not(test))]
fn one_at_a_time() -> Option<std::sync::MutexGuard<'static, ()>> {
    None
}

#[cfg(test)]
fn one_at_a_time() -> Option<std::sync::MutexGuard<'static, ()>> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    Some(TURN.lock().unwrap_or_else(|e| e.into_inner()))
}

fn update_and_spawn(
    store: &Path,
    reinstall: bool,
    fresh: bool,
    use_system: bool,
    min_time: Duration,
    report: &dyn Fn(Step),
) -> Result<()> {
    let started = Instant::now();
    let _ = report;
    check_launcher_attached()?;
    install::remove_temp_folders(store);
    remove_java_copies(store);
    let current = install::installed(store);

    // The launcher started by its own installed Java needs nothing else, as long as the
    // server does not offer another Java. Java installed here comes first: a newer Java of the
    // server must reach those players too.
    let system = system::find_launcher_java(store).filter(|_| use_system && !reinstall);
    if let (None, Some(system)) = (&current, &system) {
        // Asking the server must not delay this start for long.
        let offer = fetch_manifest(&java_urls(), &platform(), Duration::from_secs(2), PUBLIC_KEY);
        if !offer.is_ok_and(|(manifest, _)| system::same_java(&system.java_home, &manifest)) {
            system::log(store, &format!("The Java in {} is not the one of the server", system.java_home.display()));
            return launch_with_system_java(store, system, started, min_time, report);
        }
    }

    let mut urls = java_urls();

    // With Java already installed a slow server must not delay the start for long.
    let timeout = Duration::from_secs(if current.is_some() { 5 } else { 20 });
    let update = fetch_manifest(&urls, &platform(), timeout, PUBLIC_KEY).and_then(|(manifest, server)| {
        // Download from the server that answered first.
        urls.rotate_left(server);
        match install::installed(store) {
            Some(java) if !reinstall && java.manifest.sha256.eq_ignore_ascii_case(&manifest.sha256) => {
                Ok(java)
            }
            _ => install::install(
                store,
                &urls,
                &manifest,
                !fresh,
                &mut throttled(|downloaded, total| report(Step::Download(downloaded, total))),
                &mut throttled(|processed, total| report(Step::Extract(processed, total))),
            ),
        }
    });

    // If the update is impossible, the Java we already have is better than nothing.
    // Whatever goes wrong, the Java we already have is better than nothing, and so is the
    // Java of an installed launcher: the player never has to delete anything.
    let java = match (update, current, system::find_launcher_java(store)) {
        (Ok(java), _, _) => java,
        (Err(e), Some(java), _) if !reinstall => {
            system::log(store, &format!("Java update failed, using the installed one: {e:#}"));
            java
        }
        (Err(e), _, Some(system)) => {
            system::log(store, &format!("Java cannot be installed ({e:#}). Trying the Java in {}", system.java_home.display()));
            return launch_with_system_java(store, &system, started, min_time, report);
        }
        (Err(e), _, None) => return Err(e),
    };

    report(Step::Running);
    wait_for_the_window(min_time.saturating_sub(started.elapsed()));
    let log = store.join(LOG_FILE);
    // Java that cannot even be started is downloaded again next time. If that does not help,
    // the Java of an installed launcher is the way out.
    let system = system::find_launcher_java(store);
    match spawn_launcher(&java.java_home, system.as_ref(), &log) {
        Ok(_) => Ok(()),
        Err(e) => {
            system::log(store, &format!("The launcher could not be started with the Java in {}: {e:#}", java.java_home.display()));
            install::invalidate(store);
            if let Some(system) = &system {
                system::log(store, &format!("{e:#}. Trying the Java in {}", system.java_home.display()));
                return spawn_launcher(&system.java_home, Some(system), &log)
                    .map(|_| ())
                    .map_err(|e| e.context(NOT_STARTED));
            }
            Err(e.context(NOT_STARTED))
        }
    }
}

/// Start the launcher with the Java of the launcher installed on this computer.
fn launch_with_system_java(
    store: &Path,
    system: &runner::LauncherJava,
    started: Instant,
    min_time: Duration,
    report: &dyn Fn(Step),
) -> Result<()> {
    #[cfg(test)]
    let min_time = Duration::ZERO;
    report(Step::Running);
    wait_for_the_window(min_time.saturating_sub(started.elapsed()));
    system::log(store, &format!("Starting with the Java in {}", system.java_home.display()));
    spawn_launcher(&system.java_home, Some(system), &store.join(LOG_FILE))
        .map(|_| ())
        .map_err(|e| e.context(NOT_STARTED))
}

/// The window stays at least a few seconds so that the player can switch the language.
fn wait_for_the_window(time: Duration) {
    std::thread::sleep(pretend_wait(time));
}

#[cfg(not(test))]
fn pretend_wait(time: Duration) -> Duration {
    time
}

/// The checks do not wait; "for ever" stands for a start that never ends.
#[cfg(test)]
fn pretend_wait(_time: Duration) -> Duration {
    match std::env::var("PRETEND_STARTS_FOR_EVER") {
        Ok(seconds) => Duration::from_secs(seconds.parse().unwrap_or(0)),
        Err(_) => Duration::ZERO,
    }
}

/// Limit the number of UI events, but always deliver the final one.
fn throttled(mut emit: impl FnMut(u64, u64)) -> impl FnMut(u64, u64) {
    let mut last: Option<Instant> = None;
    move |done, total| {
        if done >= total || last.is_none_or(|t| t.elapsed() >= Duration::from_millis(100)) {
            last = Some(Instant::now());
            emit(done, total);
        }
    }
}

/// Language shared with the launcher: a plain `ru`, `en`, ... in the game folder.
const LANGUAGE_FILE: &str = "language.txt";

#[tauri::command]
fn get_language() -> Option<String> {
    let text = std::fs::read_to_string(store_dir().ok()?.join(LANGUAGE_FILE)).ok()?;
    // Notepad may add a byte order mark.
    Some(text.trim_start_matches('\u{feff}').trim().to_ascii_lowercase())
}

#[tauri::command]
fn set_language(language: String) -> Result<(), String> {
    let store = store_dir().map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&store)
        .and_then(|()| std::fs::write(store.join(LANGUAGE_FILE), language))
        .map_err(|e| e.to_string())
}

/// Show the folder with the logs.
#[tauri::command]
fn open_logs(app_handle: tauri::AppHandle) -> Result<(), String> {
    let store = store_dir().map_err(|e| e.to_string())?;
    app_handle
        .opener()
        .open_path(store.to_string_lossy(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn close_app(app_handle: tauri::AppHandle) -> Result<(), String> {
    app_handle.exit(0);
    Ok(())
}

#[derive(Clone, serde::Serialize)]
struct ProgressEvent {
    downloaded: u64,
    total: u64,
}

#[derive(Clone, serde::Serialize)]
struct ExtractEvent {
    processed: u64,
    total: u64,
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Held until the process exits: a second click must not start a second launcher.
    let _lock = match store_dir() {
        Ok(store) => match system::lock_instance(&store) {
            Some(lock) => lock,
            None => return,
        },
        Err(_) => None,
    };

    // The window needs WebView2 on Windows. Without it the launcher still has to start.
    if tauri::webview_version().is_err() {
        if let Err(e) = prepare_and_launch(false, false, true, Duration::ZERO, &|_| {}) {
            system::message_box(&format!(
                "Не удалось запустить лаунчер / Could not start the launcher\n\n{e:#}"
            ));
        }
        return;
    }

    #[cfg(target_family = "unix")]
    {
        std::env::set_var("__GL_THREADED_OPTIMIZATIONS", "0");
        std::env::set_var("__NV_DISABLE_EXPLICIT_SYNC", "1");
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let window = app.get_webview_window("main").unwrap();
            window.show().unwrap();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            start_download,
            close_app,
            get_language,
            set_language,
            open_logs
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
