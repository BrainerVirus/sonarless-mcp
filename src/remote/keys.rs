//! Which project a workspace is on a remote server, and when it was last synced.
use super::projects::Api;
use super::{go_json, load, save};
use crate::config::Config;
use crate::files;
use crate::sonar::api::ProjectRef;
use anyhow::{Result, bail};
use jiff::Timestamp;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

const LOCK: &str = "remotes.lock";

/// Saves that the workspace project `local_key` is `remote_key` on the remote
/// `name`; the same key (or "") removes the mapping.
pub fn set_project_key(cfg: &Config, name: &str, local_key: &str, remote_key: &str) -> Result<()> {
    let _lock = files::lock(&cfg.cache_dir, LOCK)?;
    let mut remotes = load(cfg)?;
    let Some(r) = remotes.iter_mut().find(|r| r.name == name) else {
        bail!("no remote named {name:?}");
    };
    if remote_key.is_empty() || remote_key == local_key {
        r.projects.remove(local_key);
    } else {
        r.projects.insert(local_key.into(), remote_key.into());
    }
    save(cfg, &remotes)
}

/// Remote name -> workspace project key -> when it was last synced.
type Syncs = BTreeMap<String, BTreeMap<String, String>>;

/// Sync times are state, not settings: they live in the cache dir, so
/// remotes.json (kept in dotfiles, watched by running MCP sessions) doesn't
/// change on every sync.
fn sync_file(cfg: &Config) -> PathBuf {
    cfg.cache_dir.join("remote-syncs.json")
}

fn load_syncs(cfg: &Config) -> Syncs {
    fs::read(sync_file(cfg))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default()
}

/// Records that the workspace project `local_key` was synced from the remote `name` at `at`.
pub fn mark_synced(cfg: &Config, name: &str, local_key: &str, at: SystemTime) -> Result<()> {
    let _lock = files::lock(&cfg.cache_dir, LOCK)?;
    let mut all = load_syncs(cfg);
    let at = Timestamp::try_from(at)?.to_string();
    all.entry(name.into()).or_default().insert(local_key.into(), at);
    Ok(files::replace(&sync_file(cfg), go_json(&all)?.as_bytes(), 0o644)?)
}

/// When the workspace project `local_key` was last synced from the remote `name`.
pub fn last_synced(cfg: &Config, name: &str, local_key: &str) -> Option<SystemTime> {
    crate::gofmt::parse_rfc3339(load_syncs(cfg).get(name)?.get(local_key)?)
}

/// How many of a remote's projects are listed to find a close key (ten pages of 500).
pub const MAX_PROJECTS: usize = 5000;
/// How many close keys a hint names.
const MAX_SUGGESTIONS: usize = 5;

/// How a project was found on a remote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// The saved mapping (`remote sync --key`).
    Mapped,
    /// The remote knows the detected key itself.
    Same,
    /// The only strong match among the remote's projects.
    Matched,
}

/// Where a workspace project is on a remote.
#[derive(Debug, Default)]
pub struct Resolution {
    /// The key to use there.
    pub key: Option<(String, Found)>,
    /// The closest keys there, best first, when `key` is none.
    pub suggestions: Vec<String>,
    /// The saved key, when the remote doesn't know it (any more).
    pub mapped_missing: Option<String>,
    /// The remote has more than MAX_PROJECTS projects; the rest weren't compared.
    pub truncated: bool,
}

impl Api {
    /// Finds the workspace project: the saved key (`mapped`), else `local_key`,
    /// else the only strong match among the remote's projects (see `matching`).
    /// `dir` is the project directory's name, a second hint.
    pub fn resolve(&self, mapped: Option<&str>, local_key: &str, dir: &str) -> Result<Resolution> {
        let mut res = Resolution::default();
        if let Some(mapped) = mapped.filter(|m| !m.is_empty() && *m != local_key) {
            if self.client.has_project(mapped)? {
                res.key = Some((mapped.into(), Found::Mapped));
                return Ok(res);
            }
            res.mapped_missing = Some(mapped.into());
        }
        if self.client.has_project(local_key)? {
            res.key = Some((local_key.into(), Found::Same));
            return Ok(res);
        }
        let list = self.projects()?;
        res.truncated = list.truncated;
        let (mut strong, near) = matching(&list.refs, local_key, dir);
        if strong.len() == 1 && res.mapped_missing.is_none() {
            res.key = strong.pop().map(|key| (key, Found::Matched));
            return Ok(res);
        }
        res.suggestions = closest(strong, near);
        Ok(res)
    }

    /// The keys closest to `key` (and `dir`), best first; for a hint after a call
    /// with a key the remote doesn't know.
    pub fn suggest(&self, key: &str, dir: &str) -> Result<Vec<String>> {
        let (strong, near) = matching(&self.projects()?.refs, key, dir);
        Ok(closest(strong, near))
    }
}

fn closest(mut strong: Vec<String>, near: Vec<String>) -> Vec<String> {
    strong.extend(near);
    strong.truncate(MAX_SUGGESTIONS);
    strong
}

/// The shortest normalized form a strong match may rest on, so "ui" or "app"
/// never auto-picks a project.
const MIN_STRONG_LEN: usize = 4;
/// The lowest similarity (0..1) a suggestion needs.
const NEAR_SCORE: f64 = 0.6;

/// Compares a remote's projects with the workspace's detected key and directory
/// name. A project is a strong match when, ignoring case and everything but
/// letters and digits, its key, the last ":"-segment of its key (Maven/Gradle
/// "group:artifact") or its name equals the detected key, its last segment or
/// the directory name, and that form has at least MIN_STRONG_LEN characters. Near
/// matches (not strong) score at least NEAR_SCORE on edit-distance similarity or
/// containment; both lists are best first. Only a single strong match is ever
/// used without asking.
fn matching(refs: &[ProjectRef], key: &str, dir: &str) -> (Vec<String>, Vec<String>) {
    let want = forms([key, last_segment(key), dir]);
    let mut strong = vec![];
    let mut near = vec![];
    for r in refs {
        let have = forms([&r.key, last_segment(&r.key), &r.name]);
        let pairs = || have.iter().flat_map(|h| want.iter().map(move |w| (h, w)));
        if pairs().any(|(h, w)| h == w && h.len() >= MIN_STRONG_LEN) {
            strong.push(r.key.clone());
            continue;
        }
        let best = pairs().map(|(h, w)| similarity(h, w)).fold(0.0, f64::max);
        if best >= NEAR_SCORE {
            near.push((best, r.key.clone()));
        }
    }
    strong.sort();
    near.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    (strong, near.into_iter().map(|(_, key)| key).collect())
}

/// Lowercase letters and digits only, without duplicates.
fn forms(names: [&str; 3]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for name in names {
        let form: String = name
            .chars()
            .flat_map(char::to_lowercase)
            .filter(char::is_ascii_alphanumeric)
            .collect();
        if !form.is_empty() && !out.contains(&form) {
            out.push(form);
        }
    }
    out
}

fn last_segment(key: &str) -> &str {
    key.rsplit(':').next().unwrap_or(key)
}

/// SonarQube's limit on a project key (ComponentKeys.MAX_COMPONENT_KEY_LENGTH). A
/// remote's answer can hold longer strings; they are never a close match, and
/// comparing one would cost memory and quadratic time for nothing.
const MAX_KEY_LEN: usize = 400;

/// 1 - edit distance / longer length; a form of at least MIN_STRONG_LEN characters
/// contained in the other scores at least 0.75.
fn similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if long.len() > MAX_KEY_LEN {
        return 0.0;
    }
    let score = 1.0 - levenshtein(a.as_bytes(), b.as_bytes()) as f64 / long.len() as f64;
    if short.len() >= MIN_STRONG_LEN && long.contains(short) {
        score.max(0.75)
    } else {
        score
    }
}

fn levenshtein(a: &[u8], b: &[u8]) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let swap = diagonal + usize::from(x != y);
            diagonal = row[j + 1];
            row[j + 1] = swap.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

/// Says that `key` isn't on the remote `name`, with the closest keys there;
/// callers add how to fix it.
pub fn not_found(name: &str, key: &str, res: &Resolution) -> String {
    let mut text = format!("project {key:?} is not on server {name:?}");
    if let Some(mapped) = &res.mapped_missing {
        text += &format!(" (nor is its saved key {mapped:?})");
    }
    if res.suggestions.is_empty() {
        text += "; no similar key there";
    } else {
        text += &format!("; closest keys there: {}", res.suggestions.join(", "));
    }
    if res.truncated {
        text += &format!(" (only its first {MAX_PROJECTS} projects were compared)");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::super::tests::remote;
    use super::super::{add, get};
    use super::*;
    use crate::mcp::shim::testing::{Answer, Http};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, UNIX_EPOCH};

    fn refs(list: &[(&str, &str)]) -> Vec<ProjectRef> {
        let project = |(key, name): &(&str, &str)| ProjectRef {
            key: (*key).into(),
            name: (*name).into(),
        };
        list.iter().map(project).collect()
    }

    #[test]
    fn strong_and_near_matches() {
        let refs = refs(&[
            ("com.acme:billing-service", "Billing Service"),
            ("com.acme:billing-ui", "Billing UI"),
            ("com.acme:ledger", "Ledger"),
            ("app", "App"),
        ]);
        for (key, strong, near) in [
            ("billing_service", vec!["com.acme:billing-service"], vec![]),
            ("ledger", vec!["com.acme:ledger"], vec![]),
            (
                "billing",
                vec![],
                vec!["com.acme:billing-ui", "com.acme:billing-service"],
            ),
            // Too short to be picked without asking.
            ("app", vec![], vec!["app"]),
            ("zz-weather", vec![], vec![]),
        ] {
            let (s, n) = matching(&refs, key, key);
            assert_eq!(s, strong, "{key}");
            assert_eq!(n, near, "{key}");
        }
    }

    /// A remote that knows `keys`; it counts its project listings.
    fn sonar(keys: &'static [&'static str]) -> (Http, Arc<AtomicUsize>) {
        let searches = Arc::new(AtomicUsize::new(0));
        let count = searches.clone();
        let http = Http::serve(move |r| match r.path() {
            "/api/components/show" if keys.contains(&&*r.query("component")) => Answer::json("{}"),
            "/api/components/search" => {
                count.fetch_add(1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(50)); // long enough for every caller to arrive
                let refs: Vec<_> = keys.iter().map(|k| serde_json::json!({"key": k, "name": k})).collect();
                Answer::json(serde_json::json!({"paging": {"total": keys.len()}, "components": refs}).to_string())
            }
            _ => Answer::status(404, r#"{"errors":[{"msg":"not found"}]}"#),
        });
        (http, searches)
    }

    const KEYS: &[&str] = &["com.acme:billing-service", "com.acme:billing-ui", "com.acme:ledger"];

    #[test]
    fn a_project_is_resolved_by_mapping_key_or_only_match() {
        let (http, _) = sonar(KEYS);
        let api = Api::new(&http.url, "t");
        let find = |mapped, key: &str| api.resolve(mapped, key, key).unwrap();
        let key = |r: &Resolution| r.key.clone();
        assert_eq!(
            key(&find(None, "com.acme:ledger")),
            Some(("com.acme:ledger".into(), Found::Same))
        );
        assert_eq!(
            key(&find(None, "billing-service")),
            Some(("com.acme:billing-service".into(), Found::Matched))
        );
        assert_eq!(
            key(&find(Some("com.acme:billing-ui"), "billing-service")),
            Some(("com.acme:billing-ui".into(), Found::Mapped))
        );
        let ambiguous = find(None, "billing");
        assert_eq!(ambiguous.key, None);
        assert_eq!(
            ambiguous.suggestions,
            ["com.acme:billing-ui", "com.acme:billing-service"]
        );
        // A mapping the remote lost is reported, and nothing is picked instead.
        let lost = find(Some("com.acme:gone"), "billing-service");
        assert_eq!(lost.key, None);
        assert_eq!(lost.mapped_missing.as_deref(), Some("com.acme:gone"));
        assert!(!lost.suggestions.is_empty());
    }

    #[test]
    fn concurrent_callers_share_one_listing_until_it_is_old_or_forgotten() {
        let (http, searches) = sonar(KEYS);
        thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let near = Api::new(&http.url, "t").suggest("com.acme:legder", "").unwrap();
                    assert_eq!(near[0], "com.acme:ledger");
                });
            }
        });
        let api = Api::new(&http.url, "t");
        let listed = |want, what| {
            api.suggest("x-unknown", "").unwrap();
            assert_eq!(searches.load(Ordering::SeqCst), want, "{what}");
        };
        listed(1, "one listing for all");
        api.age_projects(Duration::from_secs(5 * 60));
        listed(2, "after the TTL");
        api.forget_projects();
        listed(3, "after forgetting");
    }

    #[test]
    fn keys_longer_than_sonarqube_allows_are_never_compared() {
        assert_eq!(
            similarity("billing", &format!("billing{}", "x".repeat(MAX_KEY_LEN))),
            0.0
        );
        let edge = "a".repeat(MAX_KEY_LEN);
        assert!(similarity(&edge, &format!("{}b", &edge[1..])) > 0.99);
        assert_eq!(levenshtein(b"kitten", b"sitting"), 3);
    }

    #[test]
    fn a_saved_key_survives_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(dir.path());
        let mut work = remote("work", "https://sonar.example.com");
        work.port = 42200;
        add(&cfg, work, "tok").unwrap();
        set_project_key(&cfg, "work", "billing", "com.acme:billing").unwrap();
        add(&cfg, remote("work", "https://sonar2.example.com"), "tok2").unwrap();
        let r = get(&cfg, "work").unwrap().unwrap();
        assert_eq!(
            (r.project_key("billing"), r.project_key("other"), r.port),
            ("com.acme:billing", "other", 42200)
        );
        set_project_key(&cfg, "work", "billing", "billing").unwrap();
        assert!(get(&cfg, "work").unwrap().unwrap().projects.is_empty());
        assert!(set_project_key(&cfg, "nope", "a", "b").is_err());
    }

    #[test]
    fn sync_times_are_kept_per_remote_and_project() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_test(dir.path());
        assert_eq!(last_synced(&cfg, "work", "billing"), None);
        let at = UNIX_EPOCH + Duration::from_secs(1_793_610_000);
        mark_synced(&cfg, "work", "billing", at).unwrap();
        assert_eq!(last_synced(&cfg, "work", "billing"), Some(at));
        assert_eq!(last_synced(&cfg, "work", "ledger"), None);
        assert_eq!(last_synced(&cfg, "oss", "billing"), None);
        let text = fs::read_to_string(sync_file(&cfg)).unwrap();
        assert_eq!(
            text,
            "{\n  \"work\": {\n    \"billing\": \"2026-11-02T09:00:00Z\"\n  }\n}\n"
        );
    }
}
