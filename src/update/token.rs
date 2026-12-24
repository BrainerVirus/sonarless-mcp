//! The GitHub token release checks send. It raises the REST API's limit from 60
//! requests an hour per IP address to 5,000 per account; any account can read
//! public releases. It is only ever sent to the REST API root, never logged or
//! printed.
use crate::process;
use std::io::{self, Read};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

/// Bounds `gh auth token`: a token is a convenience, never a wait.
const GH_TIMEOUT: Duration = Duration::from_secs(1);

/// $GH_TOKEN, else $GITHUB_TOKEN, else the GitHub CLI's (asked once per
/// process), else none.
pub fn default_token() -> Option<String> {
    static GH: OnceLock<Option<String>> = OnceLock::new();
    resolve(
        |name| std::env::var(name).ok(),
        || {
            GH.get_or_init(|| gh_token(process::command(crate::files::look_path("gh")?)))
                .clone()
        },
    )
}

/// Blank variables are skipped, and gh is asked only when both are.
fn resolve(env: impl Fn(&str) -> Option<String>, gh: impl FnOnce() -> Option<String>) -> Option<String> {
    ["GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .find_map(|name| env(name).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()))
        .or_else(gh)
}

/// The token of the GitHub CLI's github.com login, or none when gh is not
/// logged in or takes longer than a second.
fn gh_token(mut gh: Command) -> Option<String> {
    gh.args(["auth", "token", "--hostname", "github.com"])
        .stderr(Stdio::null());
    let (status, out) = output_within(gh, GH_TIMEOUT).ok()?;
    let token = String::from_utf8(out).ok()?.trim().to_owned();
    (status.success() && !token.is_empty() && !token.contains(char::is_whitespace)).then_some(token)
}

/// Runs `cmd` for at most `limit` and returns its status and the first MiB of
/// its stdout.
fn output_within(mut cmd: Command, limit: Duration) -> io::Result<(ExitStatus, Vec<u8>)> {
    let (reader, writer) = io::pipe()?;
    cmd.stdout(writer);
    collect(cmd, reader, limit)
}

/// `output_within` with stderr in the same output.
pub(super) fn combined_output_within(mut cmd: Command, limit: Duration) -> io::Result<(ExitStatus, Vec<u8>)> {
    let (reader, writer) = io::pipe()?;
    cmd.stdout(writer.try_clone()?).stderr(writer);
    collect(cmd, reader, limit)
}

fn collect(mut cmd: Command, reader: io::PipeReader, limit: Duration) -> io::Result<(ExitStatus, Vec<u8>)> {
    let until = Instant::now() + limit;
    let mut child = cmd.stdin(Stdio::null()).spawn()?;
    drop(cmd); // its end of the pipe would keep the reader waiting
    let (done, output) = channel();
    thread::spawn(move || {
        let mut out = vec![];
        let read = reader.take(1 << 20).read_to_end(&mut out);
        let _ = done.send(read.map(|_| out));
    });
    // Waiting on the channel, not the pipe: a grandchild left holding it must not
    // stall us either.
    if let Ok(out) = output.recv_timeout(limit) {
        while Instant::now() < until {
            if let Some(status) = child.try_wait()? {
                return Ok((status, out?));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_comes_before_gh() {
        let both = [("GH_TOKEN", "gh-env"), ("GITHUB_TOKEN", "github-env")];
        for (env, gh, want, asks) in [
            (&both[..], Some("gh-cli"), Some("gh-env"), false),
            (&both[1..], Some("gh-cli"), Some("github-env"), false),
            (&[("GH_TOKEN", "  ")], Some("gh-cli"), Some("gh-cli"), true),
            (&[], None, None, true),
        ] {
            let mut asked = false;
            let got = resolve(
                |name| env.iter().find(|e| e.0 == name).map(|e| e.1.to_owned()),
                || {
                    asked = true;
                    gh.map(Into::into)
                },
            );
            assert_eq!((got.as_deref(), asked), (want, asks), "{env:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn gh_gives_its_token_or_none() {
        let gh = |script: &str| {
            let check = r#"[ "$*" = "auth token --hostname github.com" ] || exit 2; "#;
            let mut c = Command::new("sh");
            c.args(["-c", &format!("{check}{script}"), "gh"]);
            gh_token(c)
        };
        assert_eq!(gh("echo gho_FAKE").as_deref(), Some("gho_FAKE"));
        assert_eq!(gh("echo 'no oauth token found' >&2; exit 1"), None);
        assert_eq!(gh("echo two words"), None);
        let start = Instant::now();
        assert_eq!(gh("exec sleep 10"), None);
        assert_eq!(gh("sleep 10 & echo gho_FAKE"), None, "a grandchild holds the pipe");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    }
}
