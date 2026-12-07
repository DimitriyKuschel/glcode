//! Backend-agnostic file operations behind the Project view context menu:
//! name validation, collision-free copy names, recursive copy / cross-device move and
//! remapping of workspace-relative paths after a rename or move.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Whether pasted entries are duplicated or relocated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMode {
    Copy,
    Move,
}

/// Why a user-entered file or directory name was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    Empty,
    /// Contains `.`/`..` components, NUL bytes or is absolute.
    Invalid,
    /// Contains `/` where only a single path component is allowed (rename).
    Slash,
}

/// Validates a name typed into New File / New Directory / Rename.
///
/// With `allow_nested`, `api/v1/routes.go` is accepted and creates intermediate directories
/// (like the reference IDE). Returns the normalized relative path.
pub fn validate_entry_name(name: &str, allow_nested: bool) -> Result<String, NameError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(NameError::Empty);
    }
    if trimmed.contains('\0') || trimmed.starts_with('/') {
        return Err(NameError::Invalid);
    }
    let normalized = trimmed.trim_end_matches('/');
    if normalized.is_empty() {
        return Err(NameError::Invalid);
    }
    if !allow_nested && normalized.contains('/') {
        return Err(NameError::Slash);
    }
    if normalized
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(NameError::Invalid);
    }
    Ok(normalized.to_string())
}

/// Splits `name` into (stem, extension-with-dot). Dotfiles such as `.env` have no extension.
fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(idx) if idx > 0 => (&name[..idx], &name[idx..]),
        _ => (name, ""),
    }
}

/// Returns `name` if it is free inside `dir`, otherwise `stem_copy.ext`, `stem_copy_2.ext`, …
pub fn unique_copy_name(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    let (stem, ext) = split_name(name);
    let mut n = 1usize;
    loop {
        let candidate = if n == 1 {
            format!("{stem}_copy{ext}")
        } else {
            format!("{stem}_copy_{n}{ext}")
        };
        if !dir.join(&candidate).exists() {
            return candidate;
        }
        n += 1;
    }
}

/// True when `path` equals `ancestor` or lives below it.
///
/// Both sides are canonicalized when possible (the deepest existing ancestor of `path` is
/// resolved), so symlinked spellings of the same directory are recognised: copying a folder
/// into its own subfolder through a symlink must not recurse forever.
pub fn is_same_or_inside(path: &Path, ancestor: &Path) -> bool {
    if path == ancestor || path.starts_with(ancestor) {
        return true;
    }
    let Ok(anc) = fs::canonicalize(ancestor) else {
        return false;
    };
    let resolved = canonicalize_existing_prefix(path);
    resolved == anc || resolved.starts_with(&anc)
}

/// Canonicalizes the longest existing prefix of `path` and re-appends the rest.
fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        if let Ok(c) = fs::canonicalize(&cur) {
            let mut out = c;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cur.file_name().map(|n| n.to_os_string()), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name);
                cur = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// True when `a` and `b` name the same existing filesystem object (same device and inode on
/// Unix). Used to tell a case-only rename on a case-insensitive filesystem apart from a rename
/// onto a different file that merely differs in case.
pub fn is_same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }
}

/// Recursively copies a file, symlink or directory tree from `src` to `dst`.
pub fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, dst)
        }
        #[cfg(not(unix))]
        {
            let _ = target;
            fs::copy(src, dst).map(|_| ())
        }
    } else if meta.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        // Reserve `dst` atomically first: `fs::copy` alone overwrites an existing file, and a
        // name picked by `unique_copy_name` can be taken by a concurrent paste meanwhile.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dst)?;
        fs::copy(src, dst).map(|_| ())
    }
}

/// Copies `src` into `dir` under `name`, or `name_copy`, `name_copy_2`, … when taken.
/// Returns the destination path.
pub fn copy_to_unique(src: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    for _ in 0..64 {
        let dst = dir.join(unique_copy_name(dir, name));
        match copy_recursive(src, &dst) {
            // Raced with another writer for this name: pick the next one.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            other => return other.map(|()| dst),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        name.to_string(),
    ))
}

/// Removes a file, symlink or whole directory tree.
pub fn remove_recursive(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Moves `src` to `dst`, falling back to copy + delete across filesystems.
pub fn move_path(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(18) => {
            // EXDEV: cross-device link. Do not leave a half-copied tree behind on failure.
            if let Err(e) = copy_recursive(src, dst) {
                let _ = remove_recursive(dst);
                return Err(e);
            }
            remove_recursive(src)
        }
        Err(err) => Err(err),
    }
}

/// Rewrites a workspace-relative `path` that equals or lives under `old` so it points under `new`.
pub fn remap_rel_path(path: &str, old: &str, new: &str) -> Option<String> {
    if path == old {
        return Some(new.to_string());
    }
    let rest = path.strip_prefix(old)?.strip_prefix('/')?;
    Some(format!("{new}/{rest}"))
}

/// True when workspace-relative `path` equals `entry` or lives under directory `entry`.
pub fn rel_is_same_or_inside(path: &str, entry: &str) -> bool {
    entry.is_empty()
        || path == entry
        || path.strip_prefix(entry).is_some_and(|r| r.starts_with('/'))
}

/// Joins a workspace root with a relative path (`""` is the root itself).
pub fn join_rel(root: &Path, rel: &str) -> PathBuf {
    if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "glcode-fileops-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn distinguishes_case_variants_and_symlinked_ancestors() {
        let dir = scratch_dir("same-file");
        let lower = dir.join("foo.rs");
        let upper = dir.join("Foo.rs");
        fs::write(&lower, "a").unwrap();
        assert!(is_same_file(&lower, &lower));
        if !upper.exists() {
            // Case-sensitive filesystem: a second, different file can exist.
            fs::write(&upper, "b").unwrap();
            assert!(!is_same_file(&lower, &upper));
        }
        #[cfg(unix)]
        {
            let sub = dir.join("pkg");
            fs::create_dir_all(sub.join("inner")).unwrap();
            let link = dir.join("pkg-link");
            std::os::unix::fs::symlink(&sub, &link).unwrap();
            assert!(is_same_or_inside(&link.join("inner/copy"), &sub));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_names_for_create_and_rename() {
        assert_eq!(
            validate_entry_name("  main.go ", false),
            Ok("main.go".into())
        );
        assert_eq!(
            validate_entry_name("api/v1/routes.go", true),
            Ok("api/v1/routes.go".into())
        );
        assert_eq!(validate_entry_name("pkg/", true), Ok("pkg".into()));
        assert_eq!(validate_entry_name("api/v1", false), Err(NameError::Slash));
        assert_eq!(validate_entry_name("   ", true), Err(NameError::Empty));
        assert_eq!(
            validate_entry_name("../evil", true),
            Err(NameError::Invalid)
        );
        assert_eq!(
            validate_entry_name("/etc/passwd", true),
            Err(NameError::Invalid)
        );
        assert_eq!(validate_entry_name("a//b", true), Err(NameError::Invalid));
        assert_eq!(validate_entry_name("..", false), Err(NameError::Invalid));
    }

    #[test]
    fn remaps_paths_and_detects_containment() {
        assert_eq!(
            remap_rel_path(
                "internal/auth/service.go",
                "internal/auth",
                "internal/authn"
            ),
            Some("internal/authn/service.go".into())
        );
        assert_eq!(
            remap_rel_path("internal/auth", "internal/auth", "x"),
            Some("x".into())
        );
        assert_eq!(
            remap_rel_path("internal/authz/a.go", "internal/auth", "x"),
            None
        );
        assert!(rel_is_same_or_inside("a/b/c.go", "a/b"));
        assert!(!rel_is_same_or_inside("a/bc/c.go", "a/b"));
        assert!(rel_is_same_or_inside("anything", ""));
        assert!(is_same_or_inside(Path::new("/w/a/b"), Path::new("/w/a")));
        assert!(!is_same_or_inside(Path::new("/w/ab"), Path::new("/w/a")));
    }

    #[test]
    fn copies_moves_and_generates_unique_names() {
        let dir = scratch_dir("ops");
        fs::write(dir.join("main.go"), "package main\n").unwrap();
        fs::write(dir.join(".env"), "A=1\n").unwrap();
        assert_eq!(unique_copy_name(&dir, "other.go"), "other.go");
        assert_eq!(unique_copy_name(&dir, "main.go"), "main_copy.go");
        fs::write(dir.join("main_copy.go"), "").unwrap();
        assert_eq!(unique_copy_name(&dir, "main.go"), "main_copy_2.go");
        assert_eq!(unique_copy_name(&dir, ".env"), ".env_copy");

        fs::create_dir_all(dir.join("src/nested")).unwrap();
        fs::write(dir.join("src/nested/lib.rs"), "fn a() {}\n").unwrap();
        copy_recursive(&dir.join("src"), &dir.join("src2")).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("src2/nested/lib.rs")).unwrap(),
            "fn a() {}\n"
        );

        move_path(&dir.join("src2"), &dir.join("moved")).unwrap();
        assert!(!dir.join("src2").exists());
        assert!(dir.join("moved/nested/lib.rs").is_file());

        remove_recursive(&dir.join("moved")).unwrap();
        assert!(!dir.join("moved").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copies_never_overwrite_an_existing_destination() {
        let dir = scratch_dir("noclobber");
        fs::write(dir.join("a.txt"), "source").unwrap();
        fs::write(dir.join("taken.txt"), "keep me").unwrap();
        // A plain copy onto an existing file is refused instead of truncating it.
        let err = copy_recursive(&dir.join("a.txt"), &dir.join("taken.txt")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            fs::read_to_string(dir.join("taken.txt")).unwrap(),
            "keep me"
        );
        // `copy_to_unique` picks the next free name.
        let dst = copy_to_unique(&dir.join("a.txt"), &dir, "a.txt").unwrap();
        assert_eq!(dst, dir.join("a_copy.txt"));
        let dst2 = copy_to_unique(&dir.join("a.txt"), &dir, "a.txt").unwrap();
        assert_eq!(dst2, dir.join("a_copy_2.txt"));
        assert_eq!(fs::read_to_string(dst2).unwrap(), "source");
        fs::remove_dir_all(&dir).unwrap();
    }
}
