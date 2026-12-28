//! Filesystem operations which do not turn a link in the store into a write outside it.
//!
//! Atomic replacement is used for small files and copies. Logs which must be appended in
//! place use the platform's no-follow open flag as well as a metadata check.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn no_follow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = options;
}

fn require_regular_if_present(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Not a regular file: {}", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

pub(crate) fn open_read(path: &Path) -> io::Result<File> {
    require_regular_if_present(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    no_follow(&mut options);
    options.open(path)
}

fn open_output(path: &Path, append: bool, truncate: bool) -> io::Result<File> {
    require_regular_if_present(path)?;
    let mut options = OpenOptions::new();
    options.write(true).create(true).append(append).truncate(truncate);
    no_follow(&mut options);
    options.open(path)
}

pub(crate) fn open_append(path: &Path) -> io::Result<File> {
    open_output(path, true, false)
}

pub(crate) fn open_truncate(path: &Path) -> io::Result<File> {
    open_output(path, false, true)
}

pub(crate) fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = open_read(path)?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(data)
}

fn temporary_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or_else(|| std::ffi::OsStr::new("file"));
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        ".{}.{}.{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id(),
        nonce,
        sequence
    ))
}

fn create_temporary(path: &Path) -> io::Result<(PathBuf, File)> {
    for _ in 0..1000 {
        let temporary = temporary_path(path);
        match OpenOptions::new().write(true).create_new(true).open(&temporary) {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("Cannot allocate a temporary file beside {}", path.display()),
    ))
}

/// Replace a file without following a pre-existing symbolic link at `path`.
pub(crate) fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    let (temporary, mut file) = create_temporary(path)?;
    let result = (|| -> io::Result<()> {
        file.write_all(data)?;
        file.flush()?;
        drop(file);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Copy a regular file and atomically replace the destination without following its link.
pub(crate) fn copy(source: &Path, destination: &Path) -> io::Result<u64> {
    let mut input = open_read(source)?;
    let (temporary, mut output) = create_temporary(destination)?;
    let mut copied = 0;
    let result = (|| -> io::Result<()> {
        copied = io::copy(&mut input, &mut output)?;
        output.flush()?;
        drop(output);
        fs::rename(&temporary, destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map(|()| copied)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn writes_and_copies_do_not_follow_destination_links() {
        let root = std::env::temp_dir().join(format!("prestarter-safe-fs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let outside = root.join("outside");
        let destination = root.join("destination");
        fs::write(&outside, b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, &destination).unwrap();

        let write_result = write(&destination, b"new");
        let copied = copy(&outside, &destination);
        let contents = fs::read(&outside).unwrap();
        fs::remove_dir_all(&root).unwrap();

        assert!(write_result.is_ok(), "atomic replacement should replace the link itself: {write_result:?}");
        assert!(copied.is_ok(), "atomic copy should replace the link itself: {copied:?}");
        assert_eq!(contents, b"keep", "the link target must remain unchanged");
    }

    #[test]
    fn appends_reject_a_symbolic_link() {
        let root = std::env::temp_dir().join(format!("prestarter-safe-fs-append-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let outside = root.join("outside");
        let destination = root.join("destination");
        fs::write(&outside, b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, &destination).unwrap();

        let result = open_append(&destination);
        let contents = fs::read(&outside).unwrap();
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_err(), "an append must not follow a symbolic link");
        assert_eq!(contents, b"keep");
    }
}
