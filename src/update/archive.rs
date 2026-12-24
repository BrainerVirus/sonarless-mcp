//! The files of a release: names, checksums, the binary inside an archive, and
//! putting it in place.
use super::Error;
use crate::files;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};

/// Caps the binary extracted from an archive.
const MAX_BINARY: u64 = 200 << 20;
/// Caps everything unpacked while looking for it.
const MAX_UNPACKED: u64 = 2 * MAX_BINARY;

/// The checksums file of every release.
pub(super) const CHECKSUMS: &str = "checksums.txt";
/// The Sigstore bundle that signs it.
pub(super) const BUNDLE: &str = "checksums.txt.sigstore.json";

/// The release archive for a platform, as .github/scripts/build-archive.sh names it. The names
/// carry no version, so releases/latest/download works, and every released
/// updater looks for them: never change them.
pub(super) fn archive_name(os: &str, arch: &str) -> String {
    let ext = if os == "windows" { "zip" } else { "tar.gz" };
    format!("sonarless-mcp_{os}_{arch}.{ext}")
}

/// The hex digest listed for `name` in a checksums file ("<hex>  <name>" lines,
/// as sha256sum writes them).
pub(super) fn expected_sha256(checksums: &[u8], name: &str) -> Result<String, String> {
    let text = String::from_utf8_lossy(checksums);
    let digest = text
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            let (digest, file) = (fields.next()?, fields.next()?);
            (fields.next().is_none() && file.strip_prefix('*').unwrap_or(file) == name).then_some(digest)
        })
        .ok_or_else(|| format!("checksums file does not list {name}"))?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("checksums file has an invalid digest for {name}"));
    }
    Ok(digest.to_ascii_lowercase())
}

/// An error unless `data` hashes to the lowercase hex digest `want`.
pub(super) fn check_sha256(data: &[u8], want: &str) -> Result<(), String> {
    let got = files::sha256_hex(data, 32);
    if got == want {
        return Ok(());
    }
    Err(format!("checksum mismatch: got {got}, want {want}"))
}

/// The sonarless-mcp executable from a release archive (tar.gz, or zip for
/// Windows).
pub(super) fn extract_binary(archive: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let reading = |e: &dyn std::fmt::Display| format!("reading {name}: {e}");
    if name.ends_with(".zip") {
        let bin = "sonarless-mcp.exe";
        let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(|e| reading(&e))?;
        for i in 0..zip.len() {
            let file = zip.by_index(i).map_err(|e| reading(&e))?;
            let found = file.name().map_err(|e| reading(&e))?.rsplit('/').next() == Some(bin);
            if found && !file.is_dir() {
                return read_binary(file);
            }
        }
        return Err(format!("{name} does not contain {bin}"));
    }
    let bin = "sonarless-mcp";
    let unpacked = flate2::read::MultiGzDecoder::new(archive).take(MAX_UNPACKED);
    let mut tar = tar::Archive::new(unpacked);
    for entry in tar.entries().map_err(|e| reading(&e))? {
        let entry = entry.map_err(|e| reading(&e))?;
        let found = entry
            .path()
            .map_err(|e| reading(&e))?
            .file_name()
            .is_some_and(|n| n == bin);
        if found && entry.header().entry_type().is_file() {
            return read_binary(entry);
        }
    }
    Err(format!("{name} does not contain {bin}"))
}

fn read_binary(r: impl Read) -> Result<Vec<u8>, String> {
    let mut out = vec![];
    r.take(MAX_BINARY + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("unpacking the binary: {e}"))?;
    if out.len() as u64 > MAX_BINARY {
        return Err("binary in the archive is too large".into());
    }
    Ok(out)
}

/// The previous binary a Windows upgrade moves aside.
fn old(exe: &Path) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(".old");
    name.into()
}

/// Atomically replaces the file at `exe` with `data`, keeping its permissions.
/// The new file is written next to `exe` and renamed over it, so `exe` is either
/// the old or the new binary, never a partial one. `check` runs on the written
/// candidate before the rename; an error from it leaves `exe` untouched.
///
/// Windows cannot overwrite a running executable but can rename it, so there the
/// old binary is first moved to `exe`.old (removed by the next upgrade; a
/// timestamped name while a process still runs from it).
pub(super) fn replace_executable(
    exe: &Path,
    data: &[u8],
    check: impl FnOnce(&Path) -> Result<(), Error>,
) -> Result<(), Error> {
    let candidate = Candidate(candidate_path(exe));
    let failed = |e: io::Error| Error::Other(format!("replacing {}: {e}", exe.display()));
    let mode = mode(&fs::metadata(exe).map_err(failed)?);
    let mut file = files::create_new(&candidate.0, 0o600).map_err(|e| {
        let dir = exe.parent().unwrap_or(exe).display();
        Error::Other(format!("replacing {}: cannot write to {dir}: {e}", exe.display()))
    })?;
    file.write_all(data).and_then(|()| file.sync_all()).map_err(failed)?;
    drop(file); // an executable still open for writing cannot run
    files::chmod(&candidate.0, mode | 0o100).map_err(failed)?;
    check(&candidate.0)?;
    if cfg!(windows) {
        swap_aside(exe, &candidate.0)
    } else {
        fs::rename(&candidate.0, exe).map_err(failed)
    }
}

/// The new binary before it is in place, removed whatever happens.
struct Candidate(PathBuf);

impl Drop for Candidate {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// A name next to `exe` with its extension last, so Windows runs it.
fn candidate_path(exe: &Path) -> PathBuf {
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    let dir = exe.parent().unwrap_or(Path::new("."));
    let mut path = files::temp_name(dir, &format!(".{name}.new-")).into_os_string();
    if let Some(ext) = exe.extension() {
        path.push(".");
        path.push(ext);
    }
    path.into()
}

fn mode(m: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    return std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777;
    #[cfg(not(unix))]
    {
        let _ = m;
        0o755
    }
}

fn swap_aside(exe: &Path, candidate: &Path) -> Result<(), Error> {
    let mut old = old(exe);
    if fs::remove_file(&old).is_err_and(|e| e.kind() != io::ErrorKind::NotFound) {
        let nanos = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos();
        old = exe.with_added_extension(format!("old-{nanos}"));
    }
    let failed = |e: String| Error::Other(format!("replacing {}: {e}", exe.display()));
    fs::rename(exe, &old).map_err(|e| failed(format!("moving the running binary aside: {e}")))?;
    fs::rename(candidate, exe).map_err(|e| match fs::rename(&old, exe) {
        Ok(()) => failed(format!("installing the new binary: {e}")),
        Err(_) => failed(format!(
            "installing the new binary: {e} (the previous one is at {})",
            old.display()
        )),
    })
}

/// Deletes the binary a previous Windows upgrade moved aside.
pub(super) fn remove_old(exe: &Path) {
    let _ = fs::remove_file(old(exe));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_names_are_the_ones_every_updater_looks_for() {
        assert_eq!(archive_name("linux", "amd64"), "sonarless-mcp_linux_amd64.tar.gz");
        assert_eq!(archive_name("darwin", "arm64"), "sonarless-mcp_darwin_arm64.tar.gz");
        assert_eq!(archive_name("windows", "amd64"), "sonarless-mcp_windows_amd64.zip");
    }

    #[test]
    fn checksums_name_one_digest_per_file() {
        let digest = "AB".repeat(32);
        let sums = format!("{digest}  a.zip\n{digest} *b.zip\n12  short\n{digest}  c.zip extra\n");
        let got = |name| expected_sha256(sums.as_bytes(), name);
        assert_eq!(got("a.zip").unwrap(), "ab".repeat(32));
        assert_eq!(got("b.zip").unwrap(), "ab".repeat(32));
        assert!(got("short").unwrap_err().contains("invalid digest"));
        assert!(got("c.zip").unwrap_err().contains("does not list"));
    }

    #[test]
    fn both_archive_kinds_give_their_binary() {
        for (os, bin) in [("linux", "sonarless-mcp"), ("windows", "sonarless-mcp.exe")] {
            let name = archive_name(os, "amd64");
            let archive = super::super::fake::archive(&name, b"new");
            assert_eq!(extract_binary(&archive, &name).unwrap(), b"new", "{bin}");
            extract_binary(&archive[..archive.len() / 2], &name).unwrap_err();
        }
    }

    #[test]
    fn swapping_aside_keeps_the_old_binary() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, new) = (dir.path().join("s.exe"), dir.path().join("new"));
        fs::write(&exe, "old").unwrap();
        fs::write(&new, "new").unwrap();
        swap_aside(&exe, &new).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        assert_eq!(fs::read(dir.path().join("s.exe.old")).unwrap(), b"old");
        swap_aside(&exe, &dir.path().join("missing")).unwrap_err();
        assert_eq!(fs::read(&exe).unwrap(), b"new", "put back when the new one is missing");
        remove_old(&exe);
        assert!(!dir.path().join("s.exe.old").exists());
    }

    #[test]
    fn the_candidate_keeps_the_extension_last() {
        let p = candidate_path(Path::new("/x/sonarless-mcp.exe"));
        let name = p.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with(".sonarless-mcp.exe.new-") && name.ends_with(".exe"),
            "{name}"
        );
        assert_eq!(p.parent(), Some(Path::new("/x")));
    }
}
