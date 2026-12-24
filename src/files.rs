//! File handling shared by every module: private and atomic writes, and the
//! cross-process locks. The locks are the ones the Go versions took (flock(2) on
//! Unix, LockFileEx on Windows, on the same files), so both exclude each other
//! while an upgrade is under way.
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A held lock; dropping it releases it.
pub struct Lock(#[allow(dead_code)] File);

fn lock_file(dir: &Path, name: &str) -> io::Result<File> {
    create_dir(dir)?;
    let mut o = OpenOptions::new();
    o.read(true).write(true).create(true).truncate(false);
    set_mode(&mut o, 0o600);
    o.open(dir.join(name))
}

/// The Unix permissions a file `o` creates gets; Windows has none.
fn set_mode(o: &mut OpenOptions, mode: u32) {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(o, mode);
    #[cfg(not(unix))]
    let _ = (o, mode);
}

/// Creates a directory and its parents, writable by its owner only.
pub fn create_dir(path: &Path) -> io::Result<()> {
    make_dir(path, 0o755)
}

fn make_dir(path: &Path, mode: u32) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, mode);
    #[cfg(not(unix))]
    let _ = mode;
    b.create(path)
}

/// Opens a file for appending, creating it writable by its owner only.
pub fn append(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.append(true).create(true);
    set_mode(&mut o, 0o644);
    o.open(path)
}

/// Takes an exclusive cross-process lock, so concurrent clients don't race to
/// create the same container.
pub fn lock(dir: &Path, name: &str) -> io::Result<Lock> {
    let f = lock_file(dir, name)?;
    f.lock()?;
    Ok(Lock(f))
}

/// `lock` without waiting: none when another process holds it.
pub fn try_lock(dir: &Path, name: &str) -> io::Result<Option<Lock>> {
    let f = lock_file(dir, name)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(Lock(f))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Opens a new file with Unix permissions `mode`; it fails when the file exists.
pub fn create_new(path: &Path, mode: u32) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    set_mode(&mut o, mode);
    o.open(path)
}

/// Writes a new file only its owner can read.
pub fn create_private(path: &Path, content: &[u8]) -> io::Result<()> {
    create_new(path, 0o600)?.write_all(content)
}

/// Creates a directory (and its parents) only its owner can enter.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    make_dir(path, 0o700)
}

/// Sets Unix permissions; Windows has none.
pub fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    return fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode));
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

/// `path` with its links resolved, as other programs can use it: Windows answers
/// with a verbatim path (`\\?\C:\...`), which many of them reject.
pub fn real_path(path: &Path) -> io::Result<PathBuf> {
    let real = path.canonicalize()?;
    Ok(match real.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(drive) if drive.as_bytes().get(1) == Some(&b':') => drive.into(),
        _ => real,
    })
}

/// A name in `dir` no other process or thread uses.
pub fn temp_name(dir: &Path, prefix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().subsec_nanos();
    dir.join(format!(
        "{prefix}{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Replaces a file atomically through a temporary one next to it. The
/// permissions of an existing file are kept; a new one gets `mode`.
pub fn replace(path: &Path, content: &[u8], mode: u32) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    create_dir(dir)?;
    let tmp = temp_name(dir, ".sonarless-");
    let written = (|| {
        match fs::metadata(path) {
            // Private until it has the old file's permissions: it may hold secrets.
            Ok(old) => {
                create_private(&tmp, content)?;
                fs::set_permissions(&tmp, old.permissions())?;
            }
            Err(_) => create_new(&tmp, mode)?.write_all(content)?,
        }
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Replaces a file only its owner can read, creating its directory likewise.
pub fn write_private(path: &Path, content: &[u8]) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    create_private_dir(dir)?;
    let tmp = temp_name(dir, ".sonarless-");
    let written = create_private(&tmp, content).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// `n` random bytes from the OS, in hex.
pub fn random_hex(n: usize) -> io::Result<String> {
    let mut b = vec![0; n];
    getrandom::fill(&mut b).map_err(io::Error::other)?;
    Ok(hex(&b))
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// The first `n` bytes of the SHA-256 of `content`, in hex.
pub fn sha256_hex(content: &[u8], n: usize) -> String {
    use sha2::Digest;
    hex(&sha2::Sha256::digest(content)[..n])
}

/// The program `name` on PATH, as the OS would run it, but never from a relative
/// entry of PATH: in a cloned repository that would be the repository's program.
pub fn look_path(name: &str) -> Option<PathBuf> {
    look_in(&std::env::var_os("PATH")?, name)
}

fn look_in(path: &std::ffi::OsStr, name: &str) -> Option<PathBuf> {
    let exts: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ".com"]
    } else {
        &[""]
    };
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| exts.iter().map(move |ext| dir.join(format!("{name}{ext}"))))
        .find(|p| executable(p))
}

fn executable(p: &Path) -> bool {
    let Ok(m) = p.metadata() else { return false };
    #[cfg(unix)]
    let runs = std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = true;
    m.is_file() && runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_program_is_never_found_through_a_relative_path_entry() {
        let dir = tempfile::tempdir().unwrap();
        create_new(&dir.path().join("tool"), 0o755).unwrap();
        let there = dir.path().display().to_string();
        let up = "../".repeat(40) + there.trim_start_matches('/');
        assert!(Path::new(&up).join("tool").exists());
        for (path, found) in [(format!("{up}:"), false), (format!(":.:{there}"), true)] {
            let want = found.then(|| dir.path().join("tool"));
            assert_eq!(look_in(path.as_ref(), "tool"), want, "{path}");
        }
    }

    #[test]
    fn a_lock_excludes_until_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock(dir.path(), "x.lock").unwrap();
        assert!(try_lock(dir.path(), "x.lock").unwrap().is_none());
        drop(held);
        assert!(try_lock(dir.path(), "x.lock").unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn replace_keeps_permissions_and_leaves_no_temporary_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        write_private(&path, b"old").unwrap();
        replace(&path, b"new", 0o644).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
