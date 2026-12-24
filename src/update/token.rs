//! The GitHub token release checks send. It raises the REST API's limit from 60
//! requests an hour per IP address to 5,000 per account; any account can read
//! public releases. It is only ever sent to the REST API root, never logged or
//! printed.
use crate::process;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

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
    gh.args(["auth", "token", "--hostname", "github.com"]);
    let out = process::output_within(gh, GH_TIMEOUT).ok()?;
    let token = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !token.is_empty() && !token.contains(char::is_whitespace)).then_some(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::time::Instant;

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
