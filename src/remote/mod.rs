//! The remote SonarQube servers (e.g. a company's CI server) the MCP bridge can
//! query next to the local one. Non-secret settings live in remotes.json (safe to
//! keep in dotfiles); each token lives in its own private file under remotes/.
#![allow(dead_code)] // most of it is called by the `remote`, `doctor` and agent tool slices
mod keys;
mod projects;

#[allow(unused_imports)] // the rest is for the `remote` and agent tool slices
pub use keys::{Found, MAX_PROJECTS, Resolution, last_synced, mark_synced, not_found, set_project_key};
pub use projects::Api;

use crate::config::{self, Config};
use crate::files;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::TcpListener;
use std::path::PathBuf;
use std::{fs, io};

/// The reserved name of the built-in server.
pub const LOCAL: &str = "local";

/// One remote SonarQube server.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Remote {
    pub name: String,
    pub url: String,
    /// The default branch for tools that take one ("" = the server's main branch).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// The host port of its shared MCP container.
    pub port: u16,
    /// Maps a workspace's detected (local) project key to the remote's, when they differ (`remote sync --key`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, String>,
}

impl Remote {
    /// The key of the workspace project `local_key` on this remote: the saved
    /// mapping, else `local_key` itself.
    pub fn project_key<'a>(&'a self, local_key: &'a str) -> &'a str {
        self.projects
            .get(local_key)
            .map(String::as_str)
            .filter(|k| !k.is_empty())
            .unwrap_or(local_key)
    }
}

fn valid_name(name: &str) -> bool {
    name != LOCAL
        && name.len() <= 31
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn file(cfg: &Config) -> PathBuf {
    cfg.config_dir.join("remotes.json")
}

/// Where a remote's token is stored.
pub fn token_file(cfg: &Config, name: &str) -> PathBuf {
    cfg.config_dir.join("remotes").join(format!("{name}.token"))
}

/// The configured remotes, sorted by name.
pub fn load(cfg: &Config) -> Result<Vec<Remote>> {
    let path = file(cfg);
    let text = match fs::read(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    let remotes: Option<Vec<Remote>> = serde_json::from_slice(&text).with_context(|| path.display().to_string())?;
    let mut remotes = remotes.unwrap_or_default();
    remotes.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(remotes)
}

fn save(cfg: &Config, remotes: &[Remote]) -> Result<()> {
    Ok(files::replace(&file(cfg), go_json(&remotes)?.as_bytes(), 0o644)?)
}

/// Indented JSON as Go's encoding/json writes it to a file, `<`, `>` and `&` escaped.
fn go_json(v: &impl Serialize) -> Result<String> {
    let text = serde_json::to_string_pretty(v)?;
    Ok(text
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        + "\n")
}

/// Creates or updates a remote and stores its token. A new remote gets the next
/// free MCP port after the local one; an update keeps the port and the project
/// keys `r` doesn't give.
pub fn add(cfg: &Config, mut r: Remote, token: &str) -> Result<Remote> {
    if !valid_name(&r.name) {
        bail!(
            "invalid name {:?}: use lowercase letters, digits and dashes (not {LOCAL:?})",
            r.name
        );
    }
    r.url.truncate(r.url.trim_end_matches('/').len());
    if !r.url.starts_with("http://") && !r.url.starts_with("https://") {
        bail!("url must start with http:// or https://");
    }
    let token = token.trim();
    if token.is_empty() {
        bail!("empty token");
    }
    let mut remotes = load(cfg)?;
    match remotes.iter_mut().find(|x| x.name == r.name) {
        Some(old) => {
            if r.port == 0 {
                r.port = old.port;
            }
            if r.projects.is_empty() {
                r.projects = std::mem::take(&mut old.projects);
            }
            *old = r.clone();
        }
        None => {
            if r.port == 0 {
                r.port = next_port(cfg, &remotes)?;
            }
            remotes.push(r.clone());
        }
    }
    files::write_private(&token_file(cfg, &r.name), token.as_bytes())?;
    save(cfg, &remotes)?;
    Ok(r)
}

/// The first free port after the local MCP server's and every remote's, never
/// one sonarless-mcp itself uses.
fn next_port(cfg: &Config, remotes: &[Remote]) -> Result<u16> {
    let own = [config::SERVER_PORT, config::MCP_PORT, config::GATEWAY_PORT].map(|name| cfg.port(name));
    let last = remotes.iter().map(|r| r.port).fold(own[1], u16::max);
    (last..=u16::MAX)
        .skip(1)
        .find(|port| !own.contains(port) && port_free(*port))
        .context("no free port for the remote's MCP container")
}

fn port_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// Deletes a remote and its token.
pub fn remove(cfg: &Config, name: &str) -> Result<()> {
    let mut remotes = load(cfg)?;
    let before = remotes.len();
    remotes.retain(|r| r.name != name);
    if remotes.len() == before {
        bail!("no remote named {name:?}");
    }
    let _ = fs::remove_file(token_file(cfg, name));
    save(cfg, &remotes)
}

/// A remote's stored token.
pub fn token(cfg: &Config, name: &str) -> Result<String> {
    let text = fs::read_to_string(token_file(cfg, name)).with_context(|| {
        format!("no token for remote {name:?} (set it with `sonarless-mcp remote update {name} --token`)")
    })?;
    Ok(text.trim().into())
}

/// One remote by name.
pub fn get(cfg: &Config, name: &str) -> Result<Option<Remote>> {
    Ok(load(cfg)?.into_iter().find(|r| r.name == name))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn remote(name: &str, url: &str) -> Remote {
        Remote {
            name: name.into(),
            url: url.into(),
            ..Remote::default()
        }
    }

    /// Ports far from a real install's.
    fn cfg(dir: &std::path::Path) -> Config {
        let mut cfg = Config::for_test(dir);
        cfg.set_for_test(config::SERVER_PORT, "42133");
        cfg.set_for_test(config::MCP_PORT, "42134");
        cfg.set_for_test(config::GATEWAY_PORT, "42135");
        cfg
    }

    #[test]
    fn add_update_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(dir.path());
        let mut work = remote("work", "https://sonar.example.com/");
        work.branch = "develop".into();
        let work = add(&cfg, work, "tok1\n").unwrap();
        assert!(work.port > 42135, "own port {}", work.port);
        assert_eq!(work.url, "https://sonar.example.com");
        let oss = add(&cfg, remote("oss", "https://sonarcloud.io"), "tok2").unwrap();
        assert!(oss.port > work.port);
        let mut moved = remote("work", "https://sonar.example.com");
        moved.branch = "main".into();
        assert_eq!(add(&cfg, moved, "tok3").unwrap().port, work.port);
        let all = load(&cfg).unwrap();
        assert_eq!(all.iter().map(|r| &*r.name).collect::<Vec<_>>(), ["oss", "work"]);
        assert_eq!(all[1].branch, "main");
        assert_eq!(token(&cfg, "work").unwrap(), "tok3");
        assert!(!fs::read_to_string(file(&cfg)).unwrap().contains("tok"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(token_file(&cfg, "work")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        remove(&cfg, "work").unwrap();
        assert!(token(&cfg, "work").is_err());
        assert!(remove(&cfg, "work").is_err());
    }

    #[test]
    fn a_busy_port_is_not_handed_out() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = cfg(dir.path());
        let busy = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();
        cfg.set_for_test(config::MCP_PORT, &(port - 1).to_string());
        assert_ne!(add(&cfg, remote("a", "https://x"), "t").unwrap().port, port);
    }

    #[test]
    fn invalid_remotes_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(dir.path());
        for (name, url) in [
            ("local", "https://x"),
            ("Bad Name", "https://x"),
            ("9a", "https://x"),
            ("ok", "ftp://x"),
        ] {
            assert!(add(&cfg, remote(name, url), "t").is_err(), "{name} {url}");
        }
        assert!(add(&cfg, remote("ok", "https://x"), "  ").is_err());
    }

    #[test]
    fn the_file_is_the_one_go_writes() {
        let mut r = remote("work", "https://x/?a&b");
        r.port = 9236;
        r.projects.insert("a".into(), "g:a".into());
        let want = "[\n  {\n    \"name\": \"work\",\n    \"url\": \"https://x/?a\\u0026b\",\n    \"port\": 9236,\n    \
                    \"projects\": {\n      \"a\": \"g:a\"\n    }\n  }\n]\n";
        assert_eq!(go_json(&[r]).unwrap(), want);
    }
}
