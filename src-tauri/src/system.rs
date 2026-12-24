//! Small helpers around the operating system.
use anyhow::{bail, Result};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const LOCK_FILE: &str = "prestarter.lock";
/// Errors of the prestarter itself. The launcher has a log of its own.
pub const PRESTARTER_LOG: &str = "prestarter.log";
const MAX_LOG_SIZE: u64 = 100_000;

/// `None` if another prestarter is already working. The returned file keeps the lock.
/// A lock that cannot be created does not stop the launch.
pub fn lock_instance(store: &Path) -> Option<Option<File>> {
    let _ = fs::create_dir_all(store);
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(store.join(LOCK_FILE));
    match file {
        Ok(file) => match file.try_lock() {
            Err(TryLockError::WouldBlock) => None,
            _ => Some(Some(file)),
        },
        Err(_) => Some(None),
    }
}

/// Free bytes available on the disk of an existing folder, if the system can tell.
#[cfg(windows)]
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_for_caller: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }

    let path: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0;
    // SAFETY: the path is null-terminated and `free` outlives the call; unused outputs may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(path.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut())
    };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
pub fn free_space(_dir: &Path) -> Option<u64> {
    None
}

pub fn check_free_space(free: Option<u64>, needed: u64) -> Result<()> {
    match free {
        Some(free) if free < needed => bail!(
            "Not enough disk space: {} MB needed, {} MB free",
            needed.div_ceil(1_000_000),
            free / 1_000_000
        ),
        _ => Ok(()),
    }
}

/// Append a line with the time and version to `prestarter.log`.
pub fn log(store: &Path, message: &str) {
    let path = store.join(PRESTARTER_LOG);
    let too_big = fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_SIZE);
    let _ = fs::create_dir_all(store);
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(!too_big)
        .write(true)
        .truncate(too_big)
        .open(path)
    {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = writeln!(
            file,
            "{} v{} {message}",
            format_utc(seconds),
            env!("CARGO_PKG_VERSION")
        );
    }
}

/// `YYYY-MM-DD HH:MM:SS UTC` without a date library.
fn format_utc(seconds: u64) -> String {
    let (days, time) = (seconds / 86_400, seconds % 86_400);
    // Days to civil date, years starting in March.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

/// Used when there is no window to show the error in.
#[cfg(windows)]
pub fn message_box(text: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(window: *const u8, text: *const u16, title: *const u16, kind: u32) -> i32;
    }

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide("Haswell.Test Launcher"));
    const MB_ICONERROR: u32 = 0x10;
    // SAFETY: both strings are null-terminated and outlive the call.
    unsafe { MessageBoxW(std::ptr::null(), text.as_ptr(), title.as_ptr(), MB_ICONERROR) };
}

#[cfg(not(windows))]
pub fn message_box(text: &str) {
    eprintln!("{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_dates() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_utc(951_782_400 + 3723), "2000-02-29 01:02:03 UTC");
        assert_eq!(format_utc(1_798_761_599), "2026-12-31 23:59:59 UTC");
    }

    #[test]
    fn reports_a_full_disk() {
        assert!(check_free_space(None, u64::MAX).is_ok());
        assert!(check_free_space(Some(10), 10).is_ok());
        assert!(check_free_space(Some(9), 10).is_err());
    }

    #[test]
    fn allows_only_one_instance() {
        let store = std::env::temp_dir().join(format!("prestarter-test-lock-{}", std::process::id()));
        let first = lock_instance(&store);
        assert!(matches!(first, Some(Some(_))));
        assert!(lock_instance(&store).is_none());
        drop(first);
        assert!(lock_instance(&store).is_some());
        fs::remove_dir_all(store).unwrap();
    }
}
