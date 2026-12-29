mod config;
mod download;
mod install;
mod runner;
mod safe_fs;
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
    runner::{check_launcher_attached, launcher_log, remove_java_copies, spawn_installed_launcher, spawn_launcher},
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
    only_installed: Option<bool>,
) -> Result<(), String> {
    #[cfg(not(test))]
    return begin_start(app_handle, reinstall, fresh, use_system, only_installed);
    // The checks have no window to start it for.
    #[cfg(test)]
    {
        let _ = (app_handle, reinstall, fresh, use_system, only_installed);
        Ok(())
    }
}

/// Prepare Java and start the launcher for the window.
#[cfg(not(test))]
fn begin_start(
    app_handle: tauri::AppHandle,
    reinstall: bool,
    fresh: bool,
    use_system: Option<bool>,
    only_installed: Option<bool>,
) -> Result<(), String> {
    let use_system = use_system.unwrap_or(true);
    let only_installed = only_installed.unwrap_or(false);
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
        let prepared = if only_installed {
            launch_only_installed_java(MIN_WINDOW_TIME, &report)
        } else {
            prepare_and_launch(reinstall, fresh, use_system, MIN_WINDOW_TIME, &report)
        };
        match prepared {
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
/// `reinstall` installs the Java of the server again even if the installed one looks fine.
/// `fresh` starts that download from the beginning.
/// `use_system` false ignores the Java of an installed launcher: the checks try that too.
/// `min_time` is how long the window stays; the checks do not wait for it.
#[cfg_attr(test, allow(clippy::too_many_arguments))]
fn prepare_and_launch(
    reinstall: bool,
    fresh: bool,
    use_system: bool,
    min_time: Duration,
    report: &dyn Fn(Step),
) -> Result<()> {
    // One start after another: the checks run in one process.
    let _turn = one_at_a_time();
    let store = match store_dir() {
        Ok(store) => store,
        Err(e) => {
            system::log_beside_this_file(&format!("{e:#}"));
            return Err(anyhow::Error::msg(format!("{e:#}")));
        }
    };
    system::prepare_logs(&store);
    // A start of a test without a scene: its own folder, nothing of a scene.
    #[cfg(test)]
    let _folder_of_its_own = store_dir().ok();
    let result = update_and_spawn(&store, reinstall, fresh, use_system, min_time, report);
    if let Err(e) = &result {
        // The folder may not exist yet, or cannot be used: say so.
        let context = format!("Cannot use the folder {}", store.display());
        system::log(&store, &format!("{e:#}"));
        // The folder may not be there at all: the same reason, in the words of the game folder.
        system::log_beside_this_file(&format!("{e:#}"));
        let _ = (&context, &e);
        // A launcher start already has a precise reason and path. Adding the folder here would
        // hide that reason from the player and from the checks; update errors keep the context.
        if !e.chain().any(|cause| cause.to_string() == NOT_STARTED) {
            return Err(anyhow::Error::msg(format!("{context}: {e:#}")));
        }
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

/// Prints where the start is in the checks: a test that does not end shows its last line.
fn trace(line: &str) {
    #[cfg(test)]
    if std::env::var_os("PRESTARTER_TRACE").is_some() {
        eprintln!("  .. {line}");
    }
    #[allow(unreachable_code)]
    if !cfg!(test) {
        let _ = line;
    }
}

#[cfg_attr(test, allow(clippy::too_many_arguments))]
pub(crate) fn update_and_spawn(
    store: &Path,
    reinstall: bool,
    fresh: bool,
    use_system: bool,
    min_time: Duration,
    report: &dyn Fn(Step),
) -> Result<()> {
    #[cfg(test)]
    if !config::may_touch(store) {
        return Err(anyhow::anyhow!("Cannot use the folder {}", store.display()));
    }
    install::ensure_directory(store)?;
    trace("attached");
    let started = Instant::now();
    let _ = report;
    check_launcher_attached()?;
    trace("checked");
    install::remove_temp_folders(store);
    remove_java_copies(store);
    let current = install::installed(store);

    // The launcher started by its own installed Java needs nothing else, as long as the
    // server does not offer another Java. Java installed here comes first: a newer Java of the
    // server must reach those players too.
    let system = system::find_launcher_java(store).filter(|_| use_system && !reinstall);

    // A Java of this prestarter that did not start the launcher the last time is never used again,
    // whatever the server offers: the game starts with the Java of the launcher instead.
    let failed_sha = failed_sha256(store);
    let remembered = install::remembered(store);
    // The marker and manifest together identify the failed owned runtime. This remains
    // useful when the runtime is locked or marked unfinished and `installed` returns None.
    let failed_root = remembered.as_ref().and_then(|java| {
        failed_sha
            .as_ref()
            .is_some_and(|sha| sha.eq_ignore_ascii_case(&java.manifest.sha256))
            .then(|| java.java_home.clone())
    });
    // A marker for a different installation must not force a fallback for a healthy current
    // installation. Keep the marker for a possible later return to that installation; without
    // a manifest there is no safe way to establish ownership, so retain the conservative behavior.
    let ours_failed = failed_root.is_some() || (failed_sha.is_some() && remembered.is_none());
    let skip_failed_java = failed_root.is_some();
    let is_failed_java = |java_home: &Path| {
        failed_root
            .as_ref()
            .is_some_and(|root| runner::java_root(java_home) == root.as_path())
    };
    if let (true, Some(system)) = (ours_failed, &system) {
        system::log(store, &format!("The Java of this prestarter could not be used. Trying the Java in {}", system.java_home.display()));
        return launch_with_system_java(store, system, true, started, min_time, report);
    }

    trace("manifest of the launcher asked");
    let mut urls = java_urls();
    // With Java already installed a slow server must not delay the start for long.
    let timeout = Duration::from_secs(if current.is_some() { 5 } else { 2 });
    // Ask once when a launcher Java is available. Besides avoiding a duplicate request, this
    // lets us use its Java when it already is the offered one and our installed Java is older.
    let mut preliminary = None;
    if let Some(system) = &system {
        match fetch_manifest(&urls, &platform(), timeout, PUBLIC_KEY) {
            Ok((manifest, server)) => {
                let current_is_offer = current
                    .as_ref()
                    .is_some_and(|java| system::versions_match(&java.manifest.version, &manifest.version));
                if current.is_some() && !current_is_offer && system::same_java(&system.java_home, &manifest) {
                    system::log(store, &format!("The Java in {} is already the one of the server", system.java_home.display()));
                    return launch_with_system_java(store, system, ours_failed, started, min_time, report);
                }
                preliminary = Some(Ok((manifest, server)));
            }
            Err(error) => {
                if current.is_none() {
                    // An unreachable server is a reason to use the launcher's Java. A different
                    // offered Java is not: it must be installed (or its failure reported) first.
                    system::log(store, &format!("The Java in {} is not the one of the server", system.java_home.display()));
                    return launch_with_system_java(store, system, ours_failed, started, min_time, report);
                }
                preliminary = Some(Err(error));
            }
        }
    }

    trace("manifest asked");
    let fetched = match preliminary {
        Some(result) => result,
        None => fetch_manifest(&urls, &platform(), timeout, PUBLIC_KEY),
    };

    // An exactly matching installation is handled below, where a failed start can still clean
    // up an installation owned by this Prestarter. Otherwise, even if an old manifest exists,
    // use an already unpacked runtime with the offered version instead of downloading a duplicate.
    // Check the legacy candidate and every runtime in `updates`: this is read-only and never
    // invents ownership for a Java that belongs to the launcher.
    if let Ok((manifest, _)) = &fetched {
        let current_is_offer = current.as_ref().is_some_and(|java| {
            system::versions_match(&java.manifest.version, &manifest.version)
                && java.manifest.sha256.eq_ignore_ascii_case(&manifest.sha256)
        });
        if !reinstall && !current_is_offer {
            let mut existing = system::find_existing_java_in_store(store)
                .into_iter()
                .chain(runner::our_java_folders(store))
                .chain(system::find_java_in(store))
                .filter_map(|java_home| runner::java_home_in(&java_home))
                .filter(|java_home| !is_failed_java(java_home));
            if let Some(java_home) = existing.find(|java_home| system::same_java(java_home, manifest)) {
                system::log(store, &format!("Using the existing Java in {}", java_home.display()));
                return launch_with_existing_java(store, &java_home, system.as_ref(), ours_failed, started, min_time, report);
            }
        }
    }

    let update = fetched.and_then(|(manifest, server)| {
        // Download from the server that answered first.
        urls.rotate_left(server);
        match install::installed(store) {
            Some(java)
                if !reinstall
                    && !skip_failed_java
                    && system::versions_match(&java.manifest.version, &manifest.version)
                    && java.manifest.sha256.eq_ignore_ascii_case(&manifest.sha256) =>
            {
                Ok(java)
            }
            _ => install::install_for_launch(
                store,
                &urls,
                &manifest,
                !fresh,
                &mut throttled(|downloaded, total| report(Step::Download(downloaded, total))),
                &mut throttled(|processed, total| report(Step::Extract(processed, total))),
            ),
        }
    });

    trace("manifest answered");
    // If the update is impossible, the Java we already have is better than nothing.
    // Whatever goes wrong, the Java we already have is better than nothing, and so is the
    // Java of an installed launcher: the player never has to delete anything.
    let mut java = match (update, current, system::find_launcher_java(store).filter(|_| use_system)) {
        (Ok(java), _, _) => java,
        (Err(e), Some(java), system) if !skip_failed_java && (!reinstall || system.is_none()) => {
            system::log(store, &format!("Java update failed, using the installed one: {e:#}"));
            // The error can belong to the newly offered manifest or archive, not to this
            // installation. Keep its ownership record: invalidating it here would make the
            // healthy fallback a foreign runtime on the next start and could lose the only
            // record needed to repair it.
            java
        }
        (Err(e), None, None) => {
            if let Some(java_home) = system::find_existing_java(store, use_system)
                .filter(|java_home| !is_failed_java(java_home))
            {
                system::log(store, &format!("Java cannot be installed ({e:#}). Trying the existing Java in {}", java_home.display()));
                return launch_with_existing_java(store, &java_home, None, ours_failed, started, min_time, report);
            }
            return Err(e);
        }
        (Err(e), _, Some(system)) => {
            system::log(store, &format!("Java cannot be installed ({e:#}). Trying the Java in {}", system.java_home.display()));
            return launch_with_system_java(store, &system, ours_failed, started, min_time, report);
        }
        (Err(e), _, None) => return Err(e),
    };

    report(Step::Running);
    wait_for_the_window(min_time.saturating_sub(started.elapsed()));
    let log = launcher_log(store);
    // Java that cannot even be started is downloaded again next time. If that does not help,
    // the Java of an installed launcher is the way out.
    let system = system::find_launcher_java(store).filter(|_| use_system);
    match spawn_installed_launcher(&java.java_home, system.as_ref(), &log, ours_failed) {
        Ok(_) => {
            java.commit_previous();
            // A newly installed runtime has now started successfully. Do not let an old
            // failure marker make the next start distrust this working installation.
            clear_failure(store);
            Ok(())
        }
        Err(e) => {
            system::log(store, &format!("The launcher could not be started with the Java in {}: {e:#}", java.java_home.display()));
            let mut restored = None;
            if java.has_previous() {
                match java.rollback_previous(store) {
                    Ok(previous) => {
                        restored = Some(previous);
                        system::log(store, "The new Java could not be started; restored the previous installation");
                        // The new runtime is gone. Restore the marker state that belonged to
                        // the predecessor instead of leaving a marker for a different SHA.
                        match failed_sha.as_deref() {
                            Some(sha) => {
                                let _ = safe_fs::write(&store.join(FAILED_FILE), sha.as_bytes());
                            }
                            None => clear_failure(store),
                        }
                    }
                    Err(rollback_error) => {
                        // A locked or otherwise unrestorable replacement must not be followed
                        // by a new manifest write: that could make the old manifest name it.
                        // Remember only the failed SHA when the new manifest is still current;
                        // never overwrite the marker of an already restored predecessor.
                        system::log(store, &format!("Could not restore the previous Java: {rollback_error:#}"));
                        let current_is_failed = install::remembered(store)
                            .map(|current| current.manifest.sha256.eq_ignore_ascii_case(&java.manifest.sha256))
                            .unwrap_or(true);
                        if current_is_failed {
                            let _ = safe_fs::write(&store.join(FAILED_FILE), java.manifest.sha256.as_bytes());
                        }
                    }
                }
            } else {
                remember_failure(store, &java);
                // Nothing of ours stays behind that could not be used: the folder goes too.
                runner::remove_java_in_use(store, &java.java_home);
            }
            if let Some(previous) = restored {
                // A previously failed runtime is not retried. Otherwise the restored predecessor
                // is a real fallback, not just a folder left on disk for the next invocation.
                let already_failed = failed_sha
                    .as_deref()
                    .is_some_and(|sha| sha.eq_ignore_ascii_case(&previous.manifest.sha256));
                if !already_failed {
                    system::log(store, &format!("Trying the restored Java in {}", previous.java_home.display()));
                    match spawn_installed_launcher(&previous.java_home, system.as_ref(), &log, false) {
                        Ok(_) => {
                            // Clear only a marker for this runtime. A marker for a different
                            // installation must survive a successful read-only fallback.
                            if failed_sha256(store)
                                .is_none_or(|sha| sha.eq_ignore_ascii_case(&previous.manifest.sha256))
                            {
                                clear_failure(store);
                            }
                            return Ok(());
                        }
                        Err(restored_error) => {
                            system::log(store, &format!("The restored Java also failed: {restored_error:#}"));
                            // The predecessor was restored successfully, so its failure must not
                            // turn into cleanup of that restored runtime. Keep it for the next
                            // repair attempt and remember only its own failure state.
                            remember_failure(store, &previous);
                        }
                    }
                }
            }
            if let Some(system) = &system {
                system::log(store, &format!("{e:#}. Trying the Java in {}", system.java_home.display()));
                if let Err(fallback) = launch_with_system_java(store, system, true, started, min_time, report) {
                    system::log(store, &format!("The fallback also failed: {fallback:#}"));
                } else {
                    return Ok(());
                }
            }
            // Keep the error of the Java that was actually tried first. If the fallback failed
            // too, its path must not hide the more useful original reason.
            Err(e.context(NOT_STARTED))
        }
    }
}

/// Remembers, in the game folder, that a Java of this prestarter did not start the launcher.
const FAILED_FILE: &str = "prestarter-own-java-failed";

fn failed_sha256(store: &Path) -> Option<String> {
    #[cfg(test)]
    if !config::may_touch(store) {
        return None;
    }
    safe_fs::read(&store.join(FAILED_FILE))
        .ok()
        .and_then(|sha256| String::from_utf8(sha256).ok())
        .map(|sha256| sha256.trim().to_string())
        .filter(|sha256| !sha256.is_empty())
}

fn remember_failure(store: &Path, java: &install::Installed) {
    #[cfg(test)]
    if !config::may_touch(store) {
        return;
    }
    // The manifest too, so that the launcher can finish installing a Java that could not be started.
    if let Ok(json) = serde_json::to_string_pretty(&java.manifest) {
        let _ = safe_fs::write(&store.join(install::CURRENT_FILE), json.as_bytes());
    }
    let _ = safe_fs::write(&store.join(FAILED_FILE), java.manifest.sha256.as_bytes());
}

/// Forget a failure only after this Prestarter's own Java has started successfully.
/// Foreign/read-only runtimes never get a failure marker written for them.
fn clear_failure(store: &Path) {
    #[cfg(test)]
    if !config::may_touch(store) {
        return;
    }
    let _ = std::fs::remove_file(store.join(FAILED_FILE));
}

/// Start the launcher with the Java of the launcher installed on this computer.
/// `ours_failed` is true when the Java of this prestarter could not be used: the launcher is then
/// started with a Java of ours as well, and installs a working Java before anything else.
#[cfg_attr(test, allow(clippy::too_many_arguments))]
fn launch_with_system_java(
    store: &Path,
    system: &runner::LauncherJava,
    ours_failed: bool,
    started: Instant,
    min_time: Duration,
    report: &dyn Fn(Step),
) -> Result<()> {
    #[cfg(test)]
    let min_time = Duration::ZERO;
    let _ = (&started, min_time);
    report(Step::Running);
    wait_for_the_window(min_time.saturating_sub(started.elapsed()));
    system::log(store, &format!("Starting with the Java in {}", system.java_home.display()));
    let log = launcher_log(store);
    if ours_failed {
        // Our Java failed before: use the installed launcher's Java and tell the launcher to
        // install a working Java of ours itself. Do not require our damaged Java to still exist.
        return spawn_launcher(&system.java_home, Some(system), &log, true)
            .map(|_| ())
            .map_err(|e| e.context(NOT_STARTED));
    }
    match spawn_launcher(&system.java_home, Some(system), &log, false) {
        Ok(_) => return Ok(()),
        Err(e) => {
            system::log(store, &format!("The launcher could not be started with the Java in {}: {e:#}", system.java_home.display()));
        }
    }
    // If the Java of the launcher does not start the launcher either, try our installed Java.
    // `remembered` deliberately stores the installation root for ownership checks. On macOS the
    // executable is below `Contents/Home`, so derive the actual home before spawning it.
    let Some(java) = install::installed(store).or_else(|| {
        install::remembered(store).and_then(|remembered| {
            crate::runner::java_home_in(&remembered.java_home).map(|java_home| {
                install::Installed {
                    manifest: remembered.manifest,
                    java_home,
                    previous: None,
                }
            })
        })
    }) else {
        return Err(anyhow::anyhow!(NOT_STARTED));
    };
    system::log(store, &format!("Starting with the Java in {} and {}={}", java.java_home.display(), runner::ARG_OUR_JAVA_FAILED, "true"));
    spawn_launcher(&java.java_home, Some(system), &log, true)
        .map(|_| ())
        .map_err(|e| e.context(NOT_STARTED))
}

/// Start with Java that is already on disk, even when this Prestarter has no installation manifest.
/// This fallback is read-only: a failed start must not delete Java that belongs to the launcher.
fn launch_with_existing_java(
    store: &Path,
    java_home: &Path,
    system: Option<&runner::LauncherJava>,
    ours_failed: bool,
    started: Instant,
    min_time: Duration,
    report: &dyn Fn(Step),
) -> Result<()> {
    // A manifest is the only proof that this runtime belongs to this Prestarter. Foreign
    // runtimes stay read-only, but a failed owned runtime must go through the same repair
    // path as a runtime launched from `install::installed`.
    let owned_manifest = install::remembered(store).and_then(|owned| {
        (runner::java_root(java_home) == owned.java_home.as_path()).then_some(owned.manifest)
    });
    report(Step::Running);
    wait_for_the_window(min_time.saturating_sub(started.elapsed()));
    let log = launcher_log(store);
    system::log(store, &format!("Starting with the existing Java in {}", java_home.display()));
    match runner::spawn_existing_launcher(java_home, system, &log, ours_failed) {
        Ok(_) => Ok(()),
        Err(e) => {
            system::log(store, &format!("The launcher could not be started with the existing Java in {}: {e:#}", java_home.display()));
            let owned_failed = owned_manifest.is_some();
            if let Some(manifest) = owned_manifest {
                // The runtime was reusable only because its version matched. A start failure
                // still means that this owned installation must be downloaded again next time.
                remember_failure(
                    store,
                    &install::Installed {
                        manifest,
                        java_home: java_home.to_path_buf(),
                        previous: None,
                    },
                );
                runner::remove_java_in_use(store, java_home);
            } else {
                // Foreign/read-only runtimes are never adopted, written to, or removed.
            }
            // This is deliberately a separate, read-only fallback for foreign Java. Only a
            // launcher Java that the caller explicitly supplied may be tried next; the offline
            // path passes `None`.
            if let Some(system) = system {
                system::log(store, &format!("{e:#}. Trying the Java in {}", system.java_home.display()));
                if let Err(fallback) = launch_with_system_java(
                    store,
                    system,
                    ours_failed || owned_failed,
                    started,
                    min_time,
                    report,
                ) {
                    system::log(store, &format!("The fallback also failed: {fallback:#}"));
                } else {
                    return Ok(());
                }
            }
            Err(e.context(NOT_STARTED))
        }
    }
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

/// The player asked for the Java of the installed launcher: it starts the launcher and nothing
/// else is downloaded or replaced. Java that failed before is used too, the player asked for it.
#[cfg_attr(test, allow(clippy::too_many_arguments))]
fn launch_only_installed_java(min_time: Duration, report: &dyn Fn(Step)) -> Result<()> {
    let _turn = one_at_a_time();
    let store = match store_dir() {
        Ok(store) => store,
        Err(e) => {
            system::log_beside_this_file(&format!("{e:#}"));
            return Err(anyhow::Error::msg(format!("{e:#}")));
        }
    };
    #[cfg(test)]
    if !config::may_touch(&store) {
        // A start of another test: nothing is done at all.
        return Err(anyhow::Error::msg(format!("Cannot use the folder {}: Access is denied", store.display())));
    }
    install::ensure_directory(&store)?;
    system::prepare_logs(&store);
    let Some(system) = system::find_launcher_java(&store) else {
        let error = anyhow::anyhow!(NOT_STARTED);
        let context = format!("Cannot use the folder {}", store.display());
        system::log(&store, &format!("The Java of an installed launcher was asked for, and there is none: {context}"));
        return Err(anyhow::Error::msg(format!("{context}: {error:#}")));
    };
    let started = Instant::now();
    #[cfg(test)]
    let min_time = Duration::ZERO;
    let _ = (&started, min_time);
    report(Step::Running);
    wait_for_the_window(min_time.saturating_sub(started.elapsed()));
    system::log(&store, &format!("The player asked for it: starting with the Java in {}", system.java_home.display()));
    spawn_launcher(&system.java_home, Some(&system), &launcher_log(&store), false)
        .map(|_| ())
        .map_err(|e| e.context(NOT_STARTED))
}

/// Language shared with the launcher: a plain `ru`, `en`, ... in the game folder.
const LANGUAGE_FILE: &str = "language.txt";

#[tauri::command]
fn get_language() -> Option<String> {
    let store = store_dir().ok()?;
    #[cfg(test)]
    if !config::may_touch(&store) {
        return None;
    }
    let text = String::from_utf8(safe_fs::read(&store.join(LANGUAGE_FILE)).ok()?).ok()?;
    // Notepad may add a byte order mark.
    Some(text.trim_start_matches('\u{feff}').trim().to_ascii_lowercase())
}

#[tauri::command]
fn set_language(language: String) -> Result<(), String> {
    let store = store_dir().map_err(|e| e.to_string())?;
    #[cfg(test)]
    if !config::may_touch(&store) {
        return Ok(());
    }
    std::fs::create_dir_all(&store)
        .and_then(|()| safe_fs::write(&store.join(LANGUAGE_FILE), language.as_bytes()))
        .map_err(|e| e.to_string())
}

/// Show the folder with all prestarter and launcher logs.
#[tauri::command]
fn open_logs(app_handle: tauri::AppHandle) -> Result<(), String> {
    let store = store_dir().map_err(|e| e.to_string())?;
    #[cfg(test)]
    if !config::may_touch(&store) {
        return Ok(());
    }
    system::prepare_logs(&store);
    let logs = system::log_dir(&store);
    if std::fs::symlink_metadata(&logs).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err("The logs directory is a symbolic link".to_string());
    }
    std::fs::create_dir_all(&logs).map_err(|e| e.to_string())?;
    app_handle
        .opener()
        .open_path(logs.to_string_lossy().into_owned(), None::<&str>)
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
            system::message_box(&format!("Не удалось запустить лаунчер / Could not start the launcher\n{e:#}"));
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
