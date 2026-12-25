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

#[cfg(test)]
use std::time::Duration as Duration;

static BUSY: AtomicBool = AtomicBool::new(false);

/// The window stays at least this long so that the player can switch the language.
const MIN_WINDOW_TIME: Duration = Duration::from_secs(3);

/// How often this prestarter failed before, in this run: the launcher's own Java is then the way out.
static FAILURES: AtomicU32 = AtomicU32::new(0);
/// The message when no Java could start the launcher.
const NOT_STARTED: &str = "Cannot start the launcher";

#[tauri::command]
fn start_download(app_handle: tauri::AppHandle, reinstall: bool, fresh: bool, use_system: Option<bool>) -> Result<(), String> {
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
                let error = format!("{e:#}");
                FAILURES.fetch_add(1, Ordering::SeqCst);
                // A game of this computer with its own Java can still be played.
                let fallback = !reinstall && !use_system && error != NOT_STARTED;
                if fallback {
                    let report = |step| {
                        if matches!(step, Step::Running) {
                            let _ = app_handle.emit("running", ());
                        }
                    };
                    match prepare_and_launch(false, false, true, Duration::ZERO, &report) {
                        Ok(()) => std::process::exit(0),
                        Err(other) => system::log(&store_dir().unwrap_or_default(), &format!("{other:#}")),
                    }
                }
                BUSY.store(false, Ordering::SeqCst);
                let _ = app_handle.emit("error", error);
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
/// `use_system` false ignores the Java of an installed launcher.
fn prepare_and_launch(
    reinstall: bool,
    fresh: bool,
    use_system: bool,
    min_time: Duration,
    report: &dyn Fn(Step),
) -> Result<()> {
    let store = store_dir()?;
    let result = update_and_spawn(&store, reinstall, fresh, use_system, min_time, report);
    if let Err(e) = &result {
        // The folder may not exist yet, or cannot be used: say so.
        system::log(&store, &format!("{e:#}"));
        return Err(e.context(format!("Cannot use the folder {}", store.display())));
    }
    result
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
        if !offer.is_ok_and(|offer| system::same_java(&system.java_home, &offer)) {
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
    let java = match (update, current) {
        (Ok(java), _) => java,
        (Err(e), Some(java)) if !reinstall => {
            system::log(store, &format!("Java update failed, using the installed one: {e:#}"));
            java
        }
        (Err(e), _) => return Err(e),
    };

    report(Step::Running);
    std::thread::sleep(min_time.saturating_sub(started.elapsed()));
    let log = store.join(LOG_FILE);
    // Java that cannot even be started is downloaded again next time. The Java of an installed
    // launcher is tried if the installed one fails, but not again if that failed already.
    let last_system = current.is_some() && FAILURES.load(Ordering::SeqCst) > 0;
    let system = system::find_launcher_java(store).filter(|_| use_system && !reinstall && !last_system);
    match spawn_launcher(&java.java_home, system.as_ref(), &log) {
        Ok(_) => Ok(()),
        Err(e) => {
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

/// Start the launcher with its own installed Java.
fn launch_with_system_java(
    store: &Path,
    system: &runner::LauncherJava,
    started: Instant,
    min_time: Duration,
    report: &dyn Fn(Step),
) -> Result<()> {
    report(Step::Running);
    std::thread::sleep(min_time.saturating_sub(started.elapsed()));
    system::log(store, &format!("Starting with the Java in {}", system.java_home.display()));
    spawn_launcher(&system.java_home, Some(system), &store.join(LOG_FILE))
        .map(|_| ())
        .map_err(|e| e.context(NOT_STARTED))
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
