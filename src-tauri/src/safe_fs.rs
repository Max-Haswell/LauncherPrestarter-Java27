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

/// Local metadata files have the same small bound as network manifests. In particular, a
/// corrupted or malicious `prestarter-java27.json` must not be read into memory without limit.
const MAX_METADATA_BYTES: u64 = 64 * 1024;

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

pub(crate) fn is_regular_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_dir() && !metadata.file_type().is_symlink()
    })
}

/// A hard link is not a symbolic link: `O_NOFOLLOW` cannot protect the other directory
/// entry which names the same inode. Refuse such files before an in-place writer changes
/// their contents. The check is done on the opened file, so a check/open race cannot hide a
/// link swapped in at the last moment.
fn require_single_link(file: &File) -> io::Result<()> {
    let links = file_link_count(file)?;
    if links == 1 {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Refusing to use a file with multiple hard links",
        ))
    }
}

#[cfg(unix)]
fn file_link_count(file: &File) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink())
}

#[cfg(windows)]
fn file_link_count(file: &File) -> io::Result<u64> {
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    struct ByHandleFileInformation {
        attributes: u32,
        creation_time: FileTime,
        access_time: FileTime,
        write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            handle: *mut std::ffi::c_void,
            information: *mut ByHandleFileInformation,
        ) -> i32;
    }

    // SAFETY: the handle is owned by `file`, the output structure is valid and writable for
    // the duration of the call, and all fields are plain integer/Win32 FILETIME values.
    let mut information: ByHandleFileInformation = unsafe { std::mem::zeroed() };
    // SAFETY: see above; `as_raw_handle` remains alive with the `File` borrow.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(u64::from(information.number_of_links))
    }
}

#[cfg(not(any(unix, windows)))]
fn file_link_count(_file: &File) -> io::Result<u64> {
    Ok(1)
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
    // Do not let OpenOptions truncate an existing inode before the hard-link check.
    options.write(true).create(true).append(append).truncate(false);
    no_follow(&mut options);
    let file = options.open(path)?;
    require_single_link(&file)?;
    if truncate {
        file.set_len(0)?;
    }
    Ok(file)
}

/// Open a resumable download for reading and writing without changing its contents.
pub(crate) fn open_resumable(path: &Path) -> io::Result<File> {
    require_regular_if_present(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Keep the old partial-download sharing rule: other processes may read, but may not
        // write or replace the file while this prestarter is using it.
        options.share_mode(1);
    }
    no_follow(&mut options);
    let file = options.open(path)?;
    require_single_link(&file)?;
    Ok(file)
}

/// Open the instance lock without the partial-download sharing restriction. A second
/// process must be able to open it and receive `WouldBlock` from `try_lock`.
pub(crate) fn open_instance_lock(path: &Path) -> io::Result<File> {
    require_regular_if_present(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    no_follow(&mut options);
    let file = options.open(path)?;
    require_single_link(&file)?;
    Ok(file)
}

pub(crate) fn open_append(path: &Path) -> io::Result<File> {
    open_output(path, true, false)
}

pub(crate) fn open_truncate(path: &Path) -> io::Result<File> {
    open_output(path, false, true)
}

pub(crate) fn read(path: &Path) -> io::Result<Vec<u8>> {
    let file = open_read(path)?;
    let mut data = Vec::new();
    file.take(MAX_METADATA_BYTES.saturating_add(1))
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_METADATA_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Metadata file is larger than {MAX_METADATA_BYTES} bytes: {}", path.display()),
        ));
    }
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
        // In particular, copying a file onto itself must not keep the source handle open
        // while Windows tries to replace its directory entry.
        drop(input);
        fs::rename(&temporary, destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map(|()| copied)
}

/// Move a log without ever replacing an existing destination.
///
/// `fs::rename` replaces the destination on Unix, so using it here would violate the log
/// preservation guarantee as soon as another entry appears at `destination`. Copy to a
/// newly created file instead, then remove the source only after the complete copy. If any
/// step fails, remove only a destination created by this call and leave the source intact.
pub(crate) fn move_without_overwrite(source: &Path, destination: &Path) -> bool {
    if !is_regular_file(source) || fs::symlink_metadata(destination).is_ok() {
        return false;
    }
    let mut input = match open_read(source) {
        Ok(input) => input,
        Err(_) => return false,
    };
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    no_follow(&mut options);
    let mut output = match options.open(destination) {
        Ok(output) => output,
        Err(_) => return false,
    };
    let copied = io::copy(&mut input, &mut output).and_then(|_| output.flush());
    // Close both handles before removing either directory entry. In particular, Windows may
    // refuse to remove the source while the read handle is still open.
    drop(input);
    drop(output);
    if copied.is_err() {
        let _ = fs::remove_file(destination);
        return false;
    }
    if fs::remove_file(source).is_err() {
        let _ = fs::remove_file(destination);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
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

    #[cfg(unix)]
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

    #[cfg(any(unix, windows))]
    #[test]
    fn output_operations_reject_hard_links_before_writing() {
        let root = std::env::temp_dir().join(format!("prestarter-safe-fs-hard-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let outside = root.join("outside");
        let destination = root.join("destination");
        fs::write(&outside, b"keep").unwrap();
        std::fs::hard_link(&outside, &destination).unwrap();

        let append = open_append(&destination);
        let append_rejected = append.is_err();
        drop(append);
        let truncate = open_truncate(&destination);
        let truncate_rejected = truncate.is_err();
        drop(truncate);
        let resumable = open_resumable(&destination);
        let resumable_rejected = resumable.is_err();
        drop(resumable);
        let lock = open_instance_lock(&destination);
        let lock_rejected = lock.is_err();
        drop(lock);
        let contents = fs::read(&outside).unwrap();
        fs::remove_dir_all(&root).unwrap();

        assert!(append_rejected, "an append must not write through another hard link");
        assert!(truncate_rejected, "truncation must be checked before changing the inode");
        assert!(resumable_rejected, "a partial download must not write through a hard link");
        assert!(lock_rejected, "the instance lock must not alias another directory entry");
        assert_eq!(contents, b"keep");
    }

    #[test]
    fn move_never_overwrites_an_existing_destination() {
        let root = std::env::temp_dir().join(format!("prestarter-safe-fs-move-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source.log");
        let destination = root.join("destination.log");
        fs::write(&source, b"source").unwrap();
        fs::write(&destination, b"destination").unwrap();

        let refused = move_without_overwrite(&source, &destination);
        let source_contents = fs::read(&source).unwrap();
        let destination_contents = fs::read(&destination).unwrap();
        fs::remove_file(&destination).unwrap();
        let moved = move_without_overwrite(&source, &destination);
        let moved_contents = fs::read(&destination).unwrap();
        let source_exists = source.exists();
        fs::remove_dir_all(&root).unwrap();

        assert!(!refused, "an existing destination must be preserved");
        assert_eq!(source_contents, b"source");
        assert_eq!(destination_contents, b"destination");
        assert!(moved, "a free destination should accept the move: {moved}");
        assert!(!source_exists, "the source is removed only after a complete copy");
        assert_eq!(moved_contents, b"source");
    }

    #[test]
    fn metadata_reads_have_a_hard_size_limit() {
        let root = std::env::temp_dir().join(format!("prestarter-safe-fs-read-limit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("large.json");
        fs::write(&path, vec![b'x'; (MAX_METADATA_BYTES + 1) as usize]).unwrap();

        let result = read(&path);
        fs::remove_dir_all(&root).unwrap();

        assert!(result.is_err(), "an oversized local metadata file must be rejected");
    }
}
