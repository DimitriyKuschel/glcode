//! Crash-safe file writes.
//!
//! [`atomic_write`] replaces a file's contents so that a crash, power loss or a full disk in the
//! middle of the write never leaves a truncated file behind: the new bytes go to a temporary
//! file in the same directory, are flushed with `fsync`, and only then renamed over the target.
//! The original permission bits are preserved, symlinks are written through (the link itself
//! stays a link) and hard-linked files are updated in place so the other links keep seeing the
//! new content.
//!
//! [`write_private`] is the same, but the file is created with mode `0600` from the start, so
//! secrets are never readable by other users, not even for a moment.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Atomically replaces `path` with `bytes`, preserving the existing file's permissions.
///
/// Creates the file (with the process umask) when it does not exist yet. Parent directories
/// must exist.
pub fn atomic_write(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    write_impl(path.as_ref(), bytes, None)
}

/// Atomically writes `bytes` to `path` with owner-only permissions (`0600` on Unix).
///
/// Creates missing parent directories. Use this for tokens, passwords and other secrets.
pub fn write_private(path: impl AsRef<Path>, bytes: &[u8]) -> io::Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    write_impl(path, bytes, Some(0o600))
}

fn write_impl(path: &Path, bytes: &[u8], forced_mode: Option<u32>) -> io::Result<()> {
    let target = resolve_symlinks(path);
    let existing = fs::metadata(&target).ok();

    if let Some(meta) = &existing {
        if meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is a directory", target.display()),
            ));
        }
        // A rename would detach the other hard links from the new content: write in place.
        if hard_link_count(meta) > 1 {
            return write_in_place(&target, bytes, forced_mode);
        }
    }

    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let file_name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());

    let (tmp_path, mut tmp) = match create_temp(&dir, &file_name, forced_mode) {
        Ok(v) => v,
        // Directory not writable (but the file may be): fall back to an in-place write.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && existing.is_some() => {
            return write_in_place(&target, bytes, forced_mode);
        }
        Err(e) => return Err(e),
    };

    let result = (|| -> io::Result<()> {
        tmp.write_all(bytes)?;
        if forced_mode.is_none() {
            if let Some(meta) = &existing {
                fs::set_permissions(&tmp_path, meta.permissions())?;
            }
        }
        tmp.sync_all()?;
        drop(tmp);
        fs::rename(&tmp_path, &target)?;
        sync_dir(&dir);
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn create_temp(dir: &Path, file_name: &str, mode: Option<u32>) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..16 {
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{file_name}.glcode-tmp-{pid}-{n}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        set_create_mode(&mut opts, mode);
        match opts.open(&candidate) {
            Ok(f) => return Ok((candidate, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a temporary file name",
    ))
}

fn write_in_place(target: &Path, bytes: &[u8], mode: Option<u32>) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    set_create_mode(&mut opts, mode);
    let mut f = opts.open(target)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    if let Some(m) = mode {
        set_mode(target, m)?;
    }
    Ok(())
}

/// Follows symlinks so the link target is replaced instead of the link itself.
fn resolve_symlinks(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => match fs::read_link(&current) {
                Ok(link) => {
                    current = if link.is_absolute() {
                        link
                    } else {
                        current.parent().map(|p| p.join(&link)).unwrap_or(link)
                    };
                }
                Err(_) => return current,
            },
            _ => return current,
        }
    }
    current
}

#[cfg(unix)]
fn hard_link_count(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.nlink()
}

#[cfg(not(unix))]
fn hard_link_count(_meta: &fs::Metadata) -> u64 {
    1
}

#[cfg(unix)]
fn set_create_mode(opts: &mut OpenOptions, mode: Option<u32>) {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(m) = mode {
        opts.mode(m);
    }
}

#[cfg(not(unix))]
fn set_create_mode(_opts: &mut OpenOptions, _mode: Option<u32>) {}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "glcode-common-fsio-{tag}-{}-{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn replaces_content_and_leaves_no_temp_files() {
        let d = tmpdir("basic");
        let p = d.join("a.txt");
        fs::write(&p, "old").unwrap();
        atomic_write(&p, b"new content").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "new content");
        let names: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "temp file left behind: {names:?}");
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn preserves_mode_symlinks_and_hard_links() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("meta");
        let p = d.join("run.sh");
        fs::write(&p, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        atomic_write(&p, b"#!/bin/sh\necho hi\n").unwrap();
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let link = d.join("link.sh");
        std::os::unix::fs::symlink("run.sh", &link).unwrap();
        atomic_write(&link, b"via link\n").unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&p).unwrap(), "via link\n");

        let hard = d.join("hard.sh");
        fs::hard_link(&p, &hard).unwrap();
        atomic_write(&p, b"shared\n").unwrap();
        assert_eq!(fs::read_to_string(&hard).unwrap(), "shared\n");
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("private");
        let p = d.join("nested/secrets.json");
        write_private(&p, b"{}").unwrap();
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Re-writing a file that was world-readable tightens it.
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&p, b"{\"a\":1}").unwrap();
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(&d);
    }
}
