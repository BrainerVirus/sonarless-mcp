//! Removes what identifies the user, the machine, the company or a secret from
//! text that is about to leave the machine (a feedback issue). It errs on the side
//! of removing too much: the user sees the result before anything is sent.
use crate::update::REPO;
use regex_lite::{Captures, Regex};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::LazyLock;

/// What the scrubber knows about this machine.
#[derive(Default)]
pub struct Known {
    pub home: String,
    /// The login name.
    pub user: String,
    pub hostname: String,
    /// Exact secret values: tokens, passwords.
    pub secrets: Vec<String>,
    pub project_roots: Vec<String>,
    /// Project keys and names.
    pub project_keys: Vec<String>,
    /// Replaced in the doctor report only.
    pub remote_names: Vec<String>,
    /// The hosts of the remote URLs, numbered first.
    pub remote_hosts: Vec<String>,
}

pub struct Scrubber {
    known: Known,
    /// URL hosts in order of first sight: the nth is <remote-n>.
    hosts: Vec<String>,
}

/// Hosts a URL may keep: they identify nobody.
const PUBLIC_HOSTS: [&str; 6] = [
    "localhost",
    "127.0.0.1",
    "::1",
    "github.com",
    "api.github.com",
    "docs.docker.com",
];

/// Never scrubbed as a project key: a project named like the tool would erase the
/// report.
const OWN_WORDS: [&str; 7] = [
    "sonarless",
    "sonarless-mcp",
    "sonarqube",
    "sonar",
    "local",
    "main",
    "mcp",
];

/// Values after "token:", "password=" and the like that are prose or settings,
/// never a credential: HTTP verbs, auth schemes, empty markers. Any other value is
/// replaced, even a plain word.
const NOT_SECRET: [&str; 20] = [
    "get", "post", "put", "patch", "delete", "head", "options", "bearer", "basic", "true", "false", "null", "nil",
    "none", "empty", "unset", "missing", "invalid", "expired", "required",
];

fn own_word(s: &str) -> bool {
    OWN_WORDS.contains(&s.to_lowercase().as_str())
}

struct Patterns {
    sonar_token: Regex,
    github_token: Regex,
    bearer: Regex,
    secret_assign: Regex,
    url: Regex,
    ipv6: Regex,
    ipv4: Regex,
    long_opaque: Regex,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    let re = |pattern| Regex::new(pattern).expect("a valid pattern");
    Patterns {
        sonar_token: re(r"\b(?:squ|sqa|sqp)_[A-Za-z0-9]+"),
        github_token: re(r"\b(?:gh[pousr]_[A-Za-z0-9]{16,}|github_pat_[A-Za-z0-9_]{20,})"),
        bearer: re(r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=-]{8,}"),
        secret_assign: re(
            r#"(?i)\b([a-z_]*(?:token|password|passwd|secret|api[_-]?key)[a-z_]*)(["']?\s*[=:]\s*["']?)([^\s"',}]+)"#,
        ),
        url: re(r#"(?i)\b([a-z][a-z0-9+.-]*)://([^/\s"'<>()\[\]]*(?:\[[0-9a-f:]+\][^/\s"'<>()]*)?)([^\s"'<>()]*)"#),
        // A dotted tail: ::ffff:192.0.2.1
        ipv6: re(
            r"(^|[^0-9A-Za-z:])([0-9A-Fa-f]{0,4}(?::[0-9A-Fa-f]{0,4}){2,7}(?:(?:\.\d{1,3}){3})?(?:%[A-Za-z0-9_.-]+)?)($|[^0-9A-Za-z:])",
        ),
        ipv4: re(r"(^|[^0-9.])(\d{1,3}(?:\.\d{1,3}){3})($|[^0-9])"),
        long_opaque: re(r"\b[A-Za-z0-9_-]{32,}\b"),
    }
});

impl Scrubber {
    pub fn new(mut known: Known) -> Self {
        let trim = |s: &str| s.trim_end_matches(['/', '\\']).to_owned();
        known.home = trim(&known.home);
        known.secrets = known.secrets.iter().map(|s| s.trim().to_owned()).collect();
        known.secrets.retain(|s| s.len() >= 4);
        known.project_roots = known.project_roots.iter().map(|r| trim(r)).collect();
        known.project_roots.retain(|r| r.len() > 1 && *r != known.home);
        known.project_roots.sort_by_key(|r| std::cmp::Reverse(r.len()));
        known.project_keys.retain(|k| k.len() >= 3 && !own_word(k));
        known.remote_names.retain(|n| !n.is_empty());
        // The short name: the domain that follows it is taken too.
        let public = PUBLIC_HOSTS.contains(&known.hostname.to_lowercase().as_str());
        let short = known.hostname.split('.').next().unwrap_or_default();
        known.hostname = if public { String::new() } else { short.into() };
        let hosts = std::mem::take(&mut known.remote_hosts);
        let mut s = Self { known, hosts: vec![] };
        for host in hosts {
            s.url_host(&host);
        }
        s
    }

    /// The placeholder for a host that is not public.
    fn url_host(&mut self, host: &str) -> Option<String> {
        let host = host.trim_matches(['[', ']']).to_lowercase();
        if host.is_empty() || PUBLIC_HOSTS.contains(&host.as_str()) {
            return None;
        }
        let known = self.hosts.iter().position(|h| *h == host);
        let i = known.unwrap_or_else(|| {
            self.hosts.push(host);
            self.hosts.len() - 1
        });
        Some(format!("<remote-{}>", i + 1))
    }

    /// `text` with secrets, URLs of private hosts, project paths and keys, the home
    /// directory, the user and host names, e-mail addresses and private IP
    /// addresses replaced by placeholders.
    pub fn scrub(&mut self, text: &str) -> String {
        let p = &*PATTERNS;
        let mut text = text.to_owned();
        for secret in &self.known.secrets {
            text = text.replace(secret, "<token>");
        }
        text = p.sonar_token.replace_all(&text, "<token>").into();
        text = p.github_token.replace_all(&text, "<token>").into();
        text = p.bearer.replace_all(&text, "$1 <token>").into();
        text = p
            .secret_assign
            .replace_all(&text, |c: &Captures| {
                let value = &c[3];
                // A placeholder, a variable reference or a plain word ("the token: GET api/…").
                if value.starts_with(['<', '$']) || NOT_SECRET.contains(&value.to_lowercase().as_str()) {
                    return c[0].to_owned();
                }
                format!("{}{}<secret>", &c[1], &c[2])
            })
            .into();
        text = p
            .url
            .replace_all(&text, |c: &Captures| {
                let host_port = c[2].rsplit('@').next().unwrap_or_default(); // credentials in the URL
                let host = without_port(host_port);
                // The whole URL: its path can name the company too.
                self.url_host(host)
                    .unwrap_or_else(|| format!("{}://{host_port}{}", &c[1], github_path(host, &c[3], "/")))
            })
            .into();
        // Before e-mail addresses: user@host:path is a git remote, not an address.
        // One kept on a public host is set aside until the end, so the e-mail rule
        // does not take its user@host.
        let mut kept = vec![];
        text = replace_at_signs(&text, "._-", git_remote, |user, host, path| {
            self.url_host(host).unwrap_or_else(|| {
                kept.push(format!("{user}@{host}:{}", github_path(host, path, "")));
                format!("\0{}\0", kept.len() - 1)
            })
        });
        // Before the hosts: an address whose domain is a numbered host goes whole,
        // not as its local part plus <remote-N>.
        text = replace_at_signs(&text, "._%+-", email, |_, _, _| "<email>".into());

        let mut hosts: Vec<_> = self.hosts.iter().enumerate().collect();
        hosts.sort_by_key(|(_, h)| std::cmp::Reverse(h.len())); // git.corp.io before corp.io
        for (i, host) in hosts {
            text = word(&text, host, &format!("<remote-{}>", i + 1));
        }
        text = scrub_ips(&text, &p.ipv6);
        text = scrub_ips(&text, &p.ipv4);
        for root in &self.known.project_roots {
            text = replace_path(&text, root, "<project>");
        }
        text = replace_path(&text, &self.known.home, "~");
        // The project's directory in a path of another form: another OS, a mount, a
        // client's mangled "-home-alice-work-app".
        for root in &self.known.project_roots {
            let base = root.rsplit(['/', '\\']).next().unwrap_or_default();
            if base.len() >= 3 && !own_word(base) {
                text = replace(&text, base, "<project>", |before, after| {
                    before.is_some_and(|c| "/\\-".contains(c))
                        && !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                });
            }
        }
        for key in &self.known.project_keys {
            text = word(&text, key, "<project-key>");
        }
        if self.known.hostname.len() >= 2 {
            text = host_name(&text, &self.known.hostname, "<host>");
        }
        if self.known.user.len() >= 2 {
            text = name(&text, &self.known.user, "<user>");
        }
        text = p
            .long_opaque
            .replace_all(&text, |c: &Captures| {
                let word = &c[0];
                let opaque =
                    word.contains(|c: char| c.is_ascii_digit()) && word.contains(|c: char| c.is_ascii_alphabetic());
                if opaque { "<secret>".to_owned() } else { word.to_owned() }
            })
            .into();
        for (i, remote) in kept.iter().enumerate() {
            text = text.replacen(&format!("\0{i}\0"), remote, 1);
        }
        text
    }

    /// Scrubs a doctor report, where remote names are identifiers too (in
    /// user-written text a remote name such as "work" is an ordinary word and
    /// stays).
    pub fn scrub_report(&mut self, text: &str) -> String {
        let mut text = self.scrub(text);
        for (i, name) in self.known.remote_names.iter().enumerate() {
            text = word(&text, name, &format!("<remote-name-{}>", i + 1));
        }
        text
    }
}

/// The host of "host:port" or "[v6]:port"; anything else as it is.
fn without_port(host_port: &str) -> &str {
    let Some((host, _)) = host_port.rsplit_once(':') else {
        return host_port;
    };
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6,
        None if host.contains([':', '[', ']']) => host_port,
        None => host,
    }
}

/// Keeps a path on a public host, unless it names a GitHub repository other than
/// sonarless-mcp's (a company's organization).
fn github_path(host: &str, path: &str, lead: &str) -> String {
    let host = host.to_lowercase();
    let on_github = host == "github.com" || host == "api.github.com";
    if !on_github || path.trim_matches('/').is_empty() || path.to_lowercase().contains(&REPO.to_lowercase()) {
        return path.into();
    }
    format!("{lead}<repo>")
}

/// Replaces user@host... wherever `right` accepts what follows the "@"; it returns
/// the length of the host and of all it takes. The user is letters, digits and
/// `extra`. Letters and digits are those of every script, so an address with an
/// accent goes whole.
fn replace_at_signs(
    text: &str,
    extra: &str,
    right: fn(&str) -> Option<(usize, usize)>,
    mut with: impl FnMut(&str, &str, &str) -> String,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, _) in text.match_indices('@') {
        if at < done {
            continue;
        }
        let left = &text[done..at];
        let user = &left[left
            .trim_end_matches(|c: char| c.is_alphanumeric() || extra.contains(c))
            .len()..];
        let after = &text[at + 1..];
        let Some((host, all)) = right(after).filter(|_| !user.is_empty()) else {
            continue;
        };
        out += &text[done..at - user.len()];
        let rest = after[host..all].strip_prefix(':').unwrap_or_default();
        out += &with(user, &after[..host], rest);
        done = at + 1 + all;
    }
    out + &text[done..]
}

/// The length of the longest start of `s` made of characters `is` accepts.
fn span(s: &str, is: impl Fn(char) -> bool) -> usize {
    s.find(|c| !is(c)).unwrap_or(s.len())
}

/// "host:path" of a git remote.
fn git_remote(s: &str) -> Option<(usize, usize)> {
    let host = span(s, |c| c.is_alphanumeric() || ".-".contains(c));
    if !s[..host].starts_with(char::is_alphanumeric) || !s[..host].ends_with(char::is_alphanumeric) {
        return None;
    }
    let path = s[host..].strip_prefix(':')?;
    if !path.starts_with(|c: char| c.is_alphanumeric() || "~._/-".contains(c)) {
        return None;
    }
    let path = span(path, |c| !c.is_ascii_whitespace() && !"\"'<>()".contains(c));
    Some((host, host + 1 + path))
}

/// The domain of an e-mail address: labels up to the last one that starts with a
/// letter, at least two.
fn email(s: &str) -> Option<(usize, usize)> {
    let mut end = 0;
    let mut domain = None;
    for (i, label) in s.split('.').enumerate() {
        let len = span(label, |c| c.is_alphanumeric() || c == '-');
        if len == 0 {
            break;
        }
        end += usize::from(i > 0) + len;
        if i > 0 && label.starts_with(char::is_alphabetic) {
            domain = Some((end, end));
        }
        if len < label.len() {
            break;
        }
    }
    domain
}

/// Replaces whole-word occurrences of `old`: not inside a longer name (letters,
/// digits, _ and - continue a word).
fn word(text: &str, old: &str, with: &str) -> String {
    let continues = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    replace(text, old, with, |before, after| {
        !before.is_some_and(continues) && !after.starts_with(continues)
    })
}

fn no_letter_touches(before: Option<char>, after: &str) -> bool {
    !before.is_some_and(|c| c.is_ascii_alphanumeric()) && !after.starts_with(|c: char| c.is_ascii_alphanumeric())
}

/// Replaces `old` wherever no letter or digit touches it, so a user name is also
/// found inside a mangled path ("-home-alice-src").
fn name(text: &str, old: &str, with: &str) -> String {
    replace(text, old, with, no_letter_touches)
}

/// Replaces a host name with whatever domain follows it: the short name also finds
/// the FQDN the text spells out.
fn host_name(text: &str, host: &str, with: &str) -> String {
    let domain = |mut s: &str| {
        let all = s.len();
        while let Some(label) = s.strip_prefix('.') {
            let len = span(label, |c| c.is_ascii_alphanumeric() || c == '-');
            if len == 0 {
                break;
            }
            s = &label[len..];
        }
        all - s.len()
    };
    replace_longer(text, host, with, no_letter_touches, domain)
}

/// Replaces `old`, in any case, where `fits` accepts the character before it and
/// the text after it.
fn replace(text: &str, old: &str, with: &str, fits: impl Fn(Option<char>, &str) -> bool) -> String {
    replace_longer(text, old, with, fits, |_| 0)
}

/// `replace` that also takes the first `more(after)` bytes after `old`.
fn replace_longer(
    text: &str,
    old: &str,
    with: &str,
    fits: impl Fn(Option<char>, &str) -> bool,
    more: impl Fn(&str) -> usize,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut before = None;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        match after_prefix(rest, old).filter(|after| !old.is_empty() && fits(before, after)) {
            Some(after) => {
                let after = &after[more(after)..];
                out += with;
                before = rest[..rest.len() - after.len()].chars().next_back();
                rest = after;
            }
            None => {
                out.push(c);
                before = Some(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

/// What follows `prefix`, in any case, at the start of `text`.
fn after_prefix<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut chars = text.chars();
    for want in prefix.chars() {
        let c = chars.next()?;
        if c != want && fold(c) != fold(want) {
            return None;
        }
    }
    Some(chars.as_str())
}

/// The same character for every case of a letter.
fn fold(c: char) -> char {
    fn single(mut chars: impl Iterator<Item = char>, or: char) -> char {
        chars.next().filter(|_| chars.next().is_none()).unwrap_or(or)
    }
    let upper = single(c.to_uppercase(), c);
    single(upper.to_lowercase(), upper)
}

/// Replaces `dir`, in any case (Windows and macOS paths ignore it), also written
/// with the other slash and JSON-escaped (doubled backslashes), as JSON shows
/// Windows paths.
fn replace_path(text: &str, dir: &str, with: &str) -> String {
    let mut text = text.to_owned();
    for form in [dir.into(), dir.replace('\\', "/"), dir.replace('\\', r"\\")] {
        text = replace(&text, &form, with, |_, _| true);
    }
    text
}

/// Replaces each address `re` finds (group 2, between boundary groups 1 and 3)
/// that parses as one, except loopback and unspecified ones, which identify nobody.
fn scrub_ips(text: &str, re: &Regex) -> String {
    let mut text = text.to_owned();
    // Matches share no boundary character, so run twice for adjacent ones.
    for _ in 0..2 {
        text = re
            .replace_all(&text, |c: &Captures| {
                let address = c[2].split('%').next().unwrap_or_default();
                match address.parse::<IpAddr>() {
                    Ok(ip) if !identifies_nobody(ip) => format!("{}<ip>{}", &c[1], &c[3]),
                    _ => c[0].to_owned(),
                }
            })
            .into();
    }
    text
}

fn identifies_nobody(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback() || ip == Ipv4Addr::UNSPECIFIED || ip == Ipv6Addr::UNSPECIFIED
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(home: &str, user: &str) -> Known {
        Known {
            home: home.into(),
            user: user.into(),
            ..Known::default()
        }
    }

    fn check(s: &mut Scrubber, cases: &[(&str, &str)]) {
        for (text, want) in cases {
            assert_eq!(s.scrub(text), *want, "{text}");
        }
    }

    #[test]
    fn what_identifies_is_replaced_and_the_rest_stays() {
        let mut s = Scrubber::new(Known {
            hostname: "alice-laptop.corp.example".into(),
            secrets: vec!["gw-secret-123".into(), "".into()],
            project_roots: vec!["/home/alice/work/acme-billing".into()],
            project_keys: vec!["acme-billing".into(), "sonarless-mcp".into()],
            remote_names: vec!["ci".into()],
            remote_hosts: vec!["sonar.acme.internal".into()],
            ..known("/home/alice", "alice")
        });
        check(
            &mut s,
            &[
                ("/home/alice/work/acme-billing/src/a.ts", "<project>/src/a.ts"),
                ("/home/alice/.local/bin/sonarless-mcp", "~/.local/bin/sonarless-mcp"),
                (
                    "user alice on alice-laptop.corp.example and alice-laptop",
                    "user <user> on <host> and <host>",
                ),
                (
                    "/tmp/x/-home-alice-Documents/y and alicex",
                    "/tmp/x/-home-<user>-Documents/y and alicex",
                ),
                ("http://sonar.acme.internal:9000/sonar/api/x", "<remote-1>"),
                ("sonar.acme.internal is down", "<remote-1> is down"),
                ("see https://other.example.org/path?q=1 now", "see <remote-2> now"),
                ("https://bob:pw@git.corp.io/repo.git", "<remote-3>"),
                (
                    "https://github.com/BrainerVirus/sonarless-mcp/issues",
                    "https://github.com/BrainerVirus/sonarless-mcp/issues",
                ),
                (
                    "http://localhost:9234 and http://127.0.0.1:9233/sonarless-mcp",
                    "http://localhost:9234 and http://127.0.0.1:9233/sonarless-mcp",
                ),
                ("token squ_abcdef1234567890", "token <token>"),
                (
                    "Authorization: Bearer abcdefgh12345678",
                    "Authorization: Bearer <token>",
                ),
                ("gw-secret-123 leaked", "<token> leaked"),
                (
                    "password=hunter22 and api_key: 'xyz123'",
                    "password=<secret> and api_key: '<secret>'",
                ),
                (
                    "password: hunter and TOKEN=Get2",
                    "password: <secret> and TOKEN=<secret>",
                ),
                (
                    "with the local token: GET api/x and GET api/y",
                    "with the local token: GET api/x and GET api/y",
                ),
                (
                    "secret: none, password=null, token: Bearer, api_key: required",
                    "secret: none, password=null, token: Bearer, api_key: required",
                ),
                ("gh token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789", "gh token <token>"),
                ("mail alice@acme.com", "mail <email>"),
                (
                    "server at 198.51.100.7 and 192.168.1.20, not 127.0.0.1",
                    "server at <ip> and <ip>, not 127.0.0.1",
                ),
                ("project acme-billing failed", "project <project-key> failed"),
                (
                    "sonarless-mcp scan of sonarless-mcp",
                    "sonarless-mcp scan of sonarless-mcp",
                ),
                ("it does not work with ci", "it does not work with ci"),
                ("sha 3f786850e387550fdab836ed7e6dc881de23001b", "sha <secret>"),
            ],
        );
        assert_eq!(
            s.scrub_report(r#"{"id":"remote.ci","summary":"ci (http://sonar.acme.internal) unreachable"}"#),
            r#"{"id":"remote.<remote-name-1>","summary":"<remote-name-1> (<remote-1>) unreachable"}"#
        );
    }

    #[test]
    fn windows_paths_go_in_every_spelling() {
        let mut s = Scrubber::new(known(r"C:\Users\alice", "alice"));
        assert_eq!(
            s.scrub(r#"{"command": "C:\\Users\\alice\\bin\\sonarless-mcp.exe"} C:\Users\alice\x C:/Users/alice/y"#),
            r#"{"command": "~\\bin\\sonarless-mcp.exe"} ~\x ~/y"#
        );
    }

    #[test]
    fn git_remotes_lose_their_host_and_path() {
        let mut s = Scrubber::new(known("/home/alice", "alice"));
        check(
            &mut s,
            &[
                ("git@corp.acme.io:payments/acme-billing.git", "<remote-1>"),
                (
                    "origin  git@corp.acme.io:payments/other.git (fetch)",
                    "origin  <remote-1> (fetch)",
                ),
                ("ssh://git@git.acme.io:2222/payments/acme-billing.git", "<remote-2>"),
                ("ssh://git@corp.acme.io/payments/acme-billing.git", "<remote-1>"),
                ("deploy@build-01:repos/app.git", "<remote-3>"),
                (
                    "git@github.com:BrainerVirus/sonarless-mcp.git",
                    "git@github.com:BrainerVirus/sonarless-mcp.git",
                ),
                ("git@github.com:acme-corp/payments.git", "git@github.com:<repo>"),
                (
                    "https://github.com/acme-corp/payments/pull/3",
                    "https://github.com/<repo>",
                ),
                (
                    "https://github.com/BrainerVirus/sonarless-mcp/issues/9",
                    "https://github.com/BrainerVirus/sonarless-mcp/issues/9",
                ),
                ("mail alice@acme.com: it broke", "mail <email>: it broke"),
                // An address on a host already numbered as a remote goes whole: the
                // host rule must not leave its local part behind.
                ("mail john.doe@Corp.Acme.io: it broke", "mail <email>: it broke"),
                ("to ops@git.acme.io", "to <email>"),
            ],
        );
    }

    #[test]
    fn names_go_in_any_case() {
        let mut s = Scrubber::new(Known {
            hostname: "Alice-Laptop.Corp.Example".into(),
            ..known("/home/alice-smith", "alice-smith")
        });
        check(
            &mut s,
            &[
                ("Alice-Smith runs it", "<user> runs it"),
                (r"C:\Users\Alice-Smith\bin", r"C:\Users\<user>\bin"),
                ("/HOME/ALICE-SMITH/x", "~/x"),
                ("on alice-laptop.corp.example", "on <host>"),
                ("on ALICE-LAPTOP and alice-laptop.", "on <host> and <host>."),
                ("alice-smithy stays", "alice-smithy stays"),
            ],
        );
        let mut short = Scrubber::new(Known {
            hostname: "build-07".into(),
            ..Known::default()
        });
        check(
            &mut short,
            &[
                ("ssh build-07.corp.acme.io failed", "ssh <host> failed"),
                ("Build-07 is slow", "<host> is slow"),
            ],
        );
        let mut accented = Scrubber::new(known("/home/ángel", "ángel"));
        check(
            &mut accented,
            &[("/HOME/ÁNGEL/x by Ángel ángel", "~/x by <user> <user>")],
        );
    }

    #[test]
    fn only_loopback_addresses_stay() {
        let mut s = Scrubber::new(Known::default());
        check(
            &mut s,
            &[
                ("link fe80::1ff:fe23:4567:890a%eth0 up", "link <ip> up"),
                ("addr 2001:db8:85a3::8a2e:370:7334, ok", "addr <ip>, ok"),
                ("[2001:db8::1]:9000", "[<ip>]:9000"),
                ("public 8.8.4.4 and 10.0.0.7", "public <ip> and <ip>"),
                ("10.0.0.1 10.0.0.2 10.0.0.3", "<ip> <ip> <ip>"),
                ("mapped ::ffff:192.0.2.1 here", "mapped <ip> here"),
                ("[::FFFF:198.51.100.7]:443", "[<ip>]:443"),
                ("mapped loopback ::ffff:127.0.0.1", "mapped loopback ::ffff:127.0.0.1"),
                ("loopback ::1 and 127.0.0.1:9000", "loopback ::1 and 127.0.0.1:9000"),
                ("at 18:16:33 and 12:34:56:78", "at 18:16:33 and 12:34:56:78"),
                (
                    r#"{"id":"port.server","summary":"127.0.0.1:9234 free"}"#,
                    r#"{"id":"port.server","summary":"127.0.0.1:9234 free"}"#,
                ),
                ("version 2.0.0", "version 2.0.0"),
            ],
        );
    }

    #[test]
    fn the_project_directory_goes_from_foreign_paths() {
        let mut s = Scrubber::new(Known {
            project_roots: vec!["/home/alice/work/payments-api".into()],
            ..known("/home/alice", "alice")
        });
        check(
            &mut s,
            &[
                (
                    r"C:\Users\alice\work\payments-api\src",
                    r"C:\Users\<user>\work\<project>\src",
                ),
                (
                    "~/.claude/projects/-home-alice-work-payments-api/x.jsonl",
                    "~/.claude/projects/-home-<user>-work-<project>/x.jsonl",
                ),
                ("/mnt/c/work/payments-api", "/mnt/c/work/<project>"),
                ("the payments-api-v2 dir", "the payments-api-v2 dir"),
            ],
        );
    }

    /// An address or a git remote with an accented letter goes whole, without
    /// leaving a prefix or its host behind.
    #[test]
    fn addresses_in_any_script_go_whole() {
        let mut s = Scrubber::new(Known::default());
        check(
            &mut s,
            &[
                ("ÁLVARO@Ñandú.com", "<email>"),
                ("José@Ácme.com", "<email>"),
                ("jose.garcía@empresa.es", "<email>"),
                ("Ünal.Öz@sub.example.com", "<email>"),
                ("de jose.garcía@empresa.es: falla", "de <email>: falla"),
                ("(Ünal.Öz@sub.example.com)", "(<email>)"),
                ("josé@git.acme.io:pagos/app.git", "<remote-1>"),
                ("deploy@servidor-ñandú:repos/app.git", "<remote-2>"),
                (
                    "josé@github.com:BrainerVirus/sonarless-mcp.git",
                    "josé@github.com:BrainerVirus/sonarless-mcp.git",
                ),
                ("version 2.0.0@1.2.3", "version 2.0.0@1.2.3"),
                ("a@b@c.com, x@y.co.7", "a@<email>, <email>.7"),
            ],
        );
    }
}
