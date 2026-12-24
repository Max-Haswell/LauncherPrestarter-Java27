mod config;
mod download;
mod install;
mod runner;

use anyhow::Result;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager};

use crate::{
    config::{platform, store_dir, JAVA_URL},
    download::fetch_manifest,
    runner::{check_launcher_attached, spawn_launcher, LOG_FILE},
};

static BUSY: AtomicBool = AtomicBool::new(false);

/// The window stays at least this long so that the player can switch the language.
const MIN_WINDOW_TIME: Duration = Duration::from_secs(3);

#[tauri::command]
fn start_download(app_handle: tauri::AppHandle) -> Result<(), String> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    std::thread::spawn(move || {
        let result = prepare_and_launch(&app_handle);
        BUSY.store(false, Ordering::SeqCst);
        let _ = match result {
            Ok(()) => app_handle.emit("done", ()),
            Err(e) => app_handle.emit("error", format!("{e:#}")),
        };
    });
    Ok(())
}

fn prepare_and_launch(app: &tauri::AppHandle) -> Result<()> {
    let started = Instant::now();
    let store = store_dir()?;
    let current = install::installed(&store);

    // With Java already installed a slow server must not delay the start for long.
    let timeout = Duration::from_secs(if current.is_some() { 5 } else { 20 });
    let update = fetch_manifest(JAVA_URL, &platform(), timeout).and_then(|manifest| {
        match install::installed(&store) {
            Some(java) if java.manifest.sha256.eq_ignore_ascii_case(&manifest.sha256) => Ok(java),
            _ => install::install(
                &store,
                JAVA_URL,
                &manifest,
                &mut throttled(|downloaded, total| {
                    let _ = app.emit("download-progress", ProgressEvent { downloaded, total });
                }),
                &mut throttled(|processed, total| {
                    let _ = app.emit("extract-progress", ExtractEvent { processed, total });
                }),
            ),
        }
    });

    // If the update is impossible, the Java we already have is better than nothing.
    let java = match (update, current) {
        (Ok(java), _) => java,
        (Err(e), Some(java)) => {
            eprintln!("Java update failed, using the installed one: {e:#}");
            java
        }
        (Err(e), None) => return Err(e),
    };

    let _ = app.emit("running", ());
    check_launcher_attached()?;
    std::thread::sleep(MIN_WINDOW_TIME.saturating_sub(started.elapsed()));
    let log = store.join(LOG_FILE);
    // Java that cannot even be started is downloaded again next time.
    spawn_launcher(&java.java_home, &log).inspect_err(|_| install::invalidate(&store))?;
    Ok(())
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
        .invoke_handler(tauri::generate_handler![start_download, close_app, get_language, set_language])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
