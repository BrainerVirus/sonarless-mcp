//! Starts background copies of sonarless-mcp that outlive the process that
//! started them.
use crate::config::Config;
use anyhow::Result;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Stdio};

/// Starts this executable with `args` as a detached background process (own
/// session, no console, output to a log in the cache dir), so it outlives the MCP
/// client that triggered it and never holds the client's pipes.
pub fn detached(cfg: &Config, log_name: &str, args: &[&str]) -> Result<()> {
    detached_exe(&crate::process::current_exe()?, cfg, log_name, args)
}

/// `detached` for a given executable: a long-lived process whose own binary was
/// replaced (self-update) passes the path it was started from.
pub fn detached_exe(exe: &Path, cfg: &Config, log_name: &str, args: &[&str]) -> Result<()> {
    // A test binary that started itself would run the suite again.
    if cfg!(test) && crate::process::current_exe().is_ok_and(|me| me == exe) {
        anyhow::bail!(
            "refusing to spawn the test binary ({} {})",
            exe.display(),
            args.join(" ")
        );
    }
    fs::create_dir_all(&cfg.cache_dir)?;
    let log = File::options()
        .create(true)
        .append(true)
        .open(cfg.cache_dir.join(log_name))?;
    let mut cmd = Command::new(exe);
    cmd.args(args).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    detach(&mut cmd);
    let mut child = cmd.spawn()?;
    // Reaped when it exits, so a long-lived spawner (the MCP bridge) never keeps
    // an exited daemon as a <defunct> child.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Runs the command in its own session. Descriptors this process inherited (a
/// caller's `flock` lock on fd 3) get close-on-exec first: Rust marks only the
/// files it opens itself, so an inherited one would otherwise stay open in the
/// daemon for its whole life.
#[cfg(unix)]
fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    let dir = if Path::new("/proc/self/fd").exists() {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if let Some(fd) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<i32>().ok())
            .filter(|fd| *fd > 2)
        {
            // SAFETY: setting a flag on a descriptor; a closed one is an ignored error.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
    }
    // SAFETY: setsid is async-signal-safe, all that runs between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
}

/// Runs the command without a console, outside the client's process group.
#[cfg(windows)]
fn detach(cmd: &mut Command) {
    const DETACHED_PROCESS: u32 = 0x8;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::os::windows::process::CommandExt::creation_flags(
        cmd,
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
    );
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    #[test]
    fn a_detached_child_does_not_inherit_inherited_descriptors() {
        let dir = tempfile::tempdir().unwrap();
        let f = File::create(dir.path().join("lock")).unwrap();
        // An inherited descriptor arrives without close-on-exec, like this copy.
        // SAFETY: duplicating a descriptor this test owns.
        let copy = unsafe { OwnedFd::from_raw_fd(libc::fcntl(f.as_raw_fd(), libc::F_DUPFD, 100)) };
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "ls /dev/fd"]);
        detach(&mut cmd);
        let out = cmd.output().unwrap();
        let fds = String::from_utf8(out.stdout).unwrap();
        assert!(
            !fds.lines().any(|l| l == copy.as_raw_fd().to_string()),
            "inherited: {fds}"
        );
    }
}
