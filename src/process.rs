//! Starting other programs.
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

/// A command for `program`, a path or a name `files::look_path` finds, with no
/// console window on Windows.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let program = program.as_ref();
    let is_name = Path::new(program).components().count() == 1 && !Path::new(program).is_absolute();
    let found = program.to_str().filter(|_| is_name).and_then(crate::files::look_path);
    #[allow(unused_mut)]
    let mut c = Command::new(found.as_deref().map_or(program, Path::as_os_str));
    // The OS would search the relative entries of PATH too.
    #[cfg(unix)]
    if is_name && found.is_none() {
        c.env("PATH", "/nonexistent");
    }
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // CREATE_NO_WINDOW
    c
}

/// How a program ended, as Go words it.
pub fn ended(status: ExitStatus) -> String {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return match signal {
            1 => "signal: hangup".into(),
            2 => "signal: interrupt".into(),
            9 => "signal: killed".into(),
            15 => "signal: terminated".into(),
            n => format!("signal: signal {n}"),
        };
    }
    format!("exit status {}", status.code().unwrap_or(-1))
}

/// This executable's path, as it was started. On Linux the system appends
/// " (deleted)" once an upgrade replaced the file; the path itself then names the
/// new binary, which is what a restart has to run.
pub fn current_exe() -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(match exe.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
        Some(path) => path.into(),
        None => exe,
    })
}

/// `cmd.output()` for at most `limit`, keeping the first MiB of each stream.
pub fn output_within(mut cmd: Command, limit: Duration) -> io::Result<Output> {
    let until = Instant::now() + limit;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = read_all(child.stdout.take());
    let stderr = read_all(child.stderr.take());
    // Waiting on the channels, not the pipes: a grandchild left holding one must
    // not stall us either.
    let left = || until.saturating_duration_since(Instant::now());
    if let (Ok(stdout), Ok(stderr)) = (stdout.recv_timeout(left()), stderr.recv_timeout(left())) {
        loop {
            if let Some(status) = child.try_wait()? {
                let (stdout, stderr) = (stdout?, stderr?);
                return Ok(Output { status, stdout, stderr });
            }
            if left().is_zero() {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("not finished after {}", crate::gofmt::duration(limit)),
    ))
}

fn read_all(pipe: Option<impl Read + Send + 'static>) -> Receiver<io::Result<Vec<u8>>> {
    let (done, output) = channel();
    thread::spawn(move || {
        let mut out = vec![];
        let read = pipe.map_or(Ok(0), |p| p.take(1 << 20).read_to_end(&mut out));
        let _ = done.send(read.map(|_| out));
    });
    output
}
