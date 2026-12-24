//! The agent skill: its text, the copies in the clients' skills directories, and
//! the registry of those copies with the sync that keeps them at the running
//! version. The registry is ported from ytrack (github.com/BrainerVirus/youtrack-cli,
//! internal/skill).
use super::{Client, Env, at, io_error, json};
use crate::files;
use crate::update::{is_release, newer};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fs, io, thread};

const SKILL_MD: &str = include_str!("skill/SKILL.md");
const SKILL_NAME: &str = "sonarless-mcp";
const SKILL_MARKER: &str = "managed by sonarless-mcp setup";

/// In the user config dir, lists the skills directories sonarless-mcp installed the
/// skill into.
const REGISTRY_FILE: &str = "skills.json";
const LOCK_FILE: &str = "skills.lock";
/// Bounds how long a skill command waits for another sonarless-mcp that is syncing
/// the copies; it then goes on without the lock.
pub const LOCK_WAIT: Duration = Duration::from_secs(3);

// --- the skill's text ---

/// SKILL.md with metadata.version set to `version` in its front matter.
pub fn render(version: &str) -> String {
    stamp(SKILL_MD, version)
}

fn stamp(skill: &str, version: &str) -> String {
    // A Windows checkout embeds SKILL.md with CRLF: write LF everywhere.
    let skill = skill.replace("\r\n", "\n");
    let end = skill.strip_prefix("---\n").and_then(|rest| rest.find("\n---\n"));
    let Some(end) = end.map(|i| "---\n".len() + i + 1) else {
        return skill;
    };
    let (front, rest) = skill.split_at(end);
    format!("{front}metadata:\n  version: {version:?}\n{rest}")
}

/// metadata.version from a SKILL.md's front matter; empty when it has none.
pub fn version_of(skill: &str) -> String {
    let skill = skill.replace("\r\n", "\n");
    let front = skill
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---"))
        .map_or("", |(front, _)| front);
    let metadata = front.split('\n').skip_while(|l| *l != "metadata:").skip(1);
    let version = metadata
        .take_while(|l| l.starts_with(' '))
        .find_map(|l| l.trim().strip_prefix("version:"))
        .unwrap_or_default()
        .trim();
    serde_json::from_str(version).unwrap_or_else(|_| version.trim_matches('\'').into())
}

// --- copies ---

/// ~/.agents/skills, the user skills directory Codex, Grok Build (Cursor), opencode
/// and VS Code all read.
fn agents_dir(e: &Env) -> PathBuf {
    at(&e.home, ".agents/skills")
}

fn slot(dir: &Path) -> PathBuf {
    dir.join(SKILL_NAME)
}

fn skill_file(dir: &Path) -> PathBuf {
    slot(dir).join("SKILL.md")
}

/// Whose skill a directory holds.
#[derive(PartialEq, Eq)]
enum Owner {
    Nobody,
    Us,
    Foreign,
}

fn owner(dir: &Path) -> Owner {
    match fs::read(skill_file(dir)) {
        Err(_) => Owner::Nobody,
        Ok(text) if String::from_utf8_lossy(&text).contains(SKILL_MARKER) => Owner::Us,
        Ok(_) => Owner::Foreign,
    }
}

/// A skills directory slot that holds someone else's skill named sonarless-mcp; it
/// is never replaced or removed.
#[derive(Debug)]
pub struct Foreign(PathBuf);

impl fmt::Display for Foreign {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} holds a skill sonarless-mcp did not install", self.0.display())
    }
}

impl std::error::Error for Foreign {}

/// Writes the skill, stamped with `version`, to <dir>/sonarless-mcp/SKILL.md and
/// returns that file. A same-named skill the user wrote is refused (`Foreign`).
pub fn install_dir(dir: &Path, version: &str) -> Result<PathBuf> {
    if owner(dir) == Owner::Foreign {
        bail!(Foreign(slot(dir)));
    }
    let file = skill_file(dir);
    super::write_file(&file, &render(version))?;
    Ok(file)
}

/// Removes <dir>/sonarless-mcp when it holds our skill and reports whether it
/// removed anything. A symlink there is removed, not its target; a user's same-named
/// skill is refused (`Foreign`).
pub fn uninstall_dir(dir: &Path) -> Result<bool> {
    let slot = slot(dir);
    match owner(dir) {
        Owner::Nobody => return Ok(false),
        Owner::Foreign => bail!(Foreign(slot)),
        Owner::Us => {}
    }
    if slot.is_symlink() {
        // Windows removes a link to a directory as a directory.
        fs::remove_file(&slot)
            .or_else(|e| fs::remove_dir(&slot).map_err(|_| e))
            .map_err(|e| io_error("remove", &slot, &e))?;
        return Ok(true);
    }
    let file = skill_file(dir);
    fs::remove_file(&file).map_err(|e| io_error("remove", &file, &e))?;
    let _ = fs::remove_dir(&slot); // only if now empty
    Ok(true)
}

/// `r`, with a user's own skill in the way as "nothing done".
fn unless_foreign<T: Default>(r: Result<T>) -> Result<T> {
    match r {
        Err(e) if e.is::<Foreign>() => Ok(T::default()),
        r => r,
    }
}

impl Client {
    /// The user skills directory the client's copy goes to: ~/.claude/skills for
    /// Claude Code, which reads only that one, and the shared ~/.agents/skills for
    /// the others, so a client that reads both never sees the skill twice.
    pub fn skill_dir(self, e: &Env) -> PathBuf {
        match self {
            Self::Claude => at(&e.home, ".claude/skills"),
            _ => agents_dir(e),
        }
    }

    /// The client's own skills directory, where sonarless-mcp 0.17 and older
    /// installed its copy. Codex no longer reads it; the others read
    /// ~/.agents/skills as well, so a copy left there shows the skill twice.
    fn legacy_skill_dir(self, e: &Env) -> Option<PathBuf> {
        match self {
            Self::Cursor => Some(at(&e.home, ".cursor/skills")),
            Self::Opencode => Some(e.opencode_dir().join("skills")),
            Self::Codex => Some(e.var_or_home("CODEX_HOME", ".codex", "skills")),
            Self::Claude | Self::Vscode => None,
        }
    }

    /// Removes the client's copy from its legacy skills directory, forgets it, and
    /// returns the skill directory removed. A user's same-named skill there is left
    /// alone.
    pub fn retire_legacy_skill(self, e: &Env) -> Result<Option<PathBuf>> {
        let Some(dir) = self.legacy_skill_dir(e) else {
            return Ok(None);
        };
        if owner(&dir) == Owner::Foreign {
            return Ok(None);
        }
        let removed = uninstall_dir(&dir)?;
        forget(e, &dir);
        Ok(removed.then(|| slot(&dir)))
    }

    /// Writes the skill for the client, records it and retires the client's legacy
    /// copy. Returns the file written; none if the slot belongs to the user, whose
    /// skill is never replaced.
    pub fn install_skill(self, e: &Env, version: &str) -> Result<Option<PathBuf>> {
        let dir = self.skill_dir(e);
        let file = unless_foreign(install_dir(&dir, version).map(Some))?;
        if file.is_some() {
            record(e, &[dir], version);
            let _ = self.retire_legacy_skill(e);
        }
        Ok(file)
    }

    /// Deletes the client's copy if it is ours and forgets it. The shared
    /// ~/.agents/skills copy stays while another configured client reads it; the
    /// legacy copy is retired either way.
    pub fn remove_skill(self, e: &Env) -> Result<()> {
        let _ = self.retire_legacy_skill(e);
        let dir = self.skill_dir(e);
        let still_read = |o: &Self| *o != self && o.skill_dir(e) == dir && o.configured(e);
        if !Self::ALL.iter().any(still_read) && unless_foreign(uninstall_dir(&dir))? {
            forget(e, &dir);
        }
        Ok(())
    }
}

/// Every home-level skills directory sonarless-mcp knows: ~/.agents/skills (also
/// where `npx skills add` keeps its copy), each client's, then the legacy per-client
/// ones older versions installed into, whose copies are kept current until retired.
fn home_dirs(e: &Env) -> Vec<PathBuf> {
    let shared = (!e.home.as_os_str().is_empty()).then(|| agents_dir(e));
    let current = Client::ALL.iter().map(|c| c.skill_dir(e));
    let legacy = Client::ALL.iter().filter_map(|c| c.legacy_skill_dir(e));
    let mut dirs = vec![];
    for dir in shared.into_iter().chain(current).chain(legacy) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// How a recorded copy compares with a version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Holds the skill at the version.
    Current,
    /// Holds the skill at an older (or unstamped) version.
    Stale,
    /// Holds the skill from a newer sonarless-mcp, left alone by this one.
    Newer,
    /// Holds no sonarless-mcp skill (deleted or replaced).
    Missing,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Stale => "stale",
            Self::Newer => "newer",
            Self::Missing => "missing",
        }
    }
}

/// A recorded skill copy as found on disk.
#[derive(Debug)]
pub struct SkillCopy {
    /// The skills directory.
    pub dir: PathBuf,
    /// dir/sonarless-mcp
    pub path: PathBuf,
    /// metadata.version of its SKILL.md; empty when missing or unstamped.
    pub version: String,
    pub state: State,
    /// Whether sonarless-mcp keeps the copy at its version; a copy in a repository
    /// is updated by hand.
    pub managed: bool,
}

/// The copy in the recorded directory `dir`, compared with `version`.
pub fn inspect(e: &Env, dir: &Path, version: &str) -> SkillCopy {
    let text = fs::read(skill_file(dir)).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let (found, state) = if text.contains(SKILL_MARKER) {
        let found = version_of(&text);
        let state = if found == version {
            State::Current
        } else if newer(&found, version) {
            State::Newer
        } else {
            State::Stale
        };
        (found, state)
    } else {
        (String::new(), State::Missing)
    };
    SkillCopy {
        path: slot(dir),
        version: found,
        state,
        managed: managed(e, dir),
        dir: dir.into(),
    }
}

/// Whether sonarless-mcp keeps the copy in skills directory `dir` at its own
/// version: `dir` is a client's skills directory, or under the home directory and
/// not inside a git work tree. A copy in a repository is the repository's: it changes
/// only through `sonarless-mcp skill install --dir`.
fn managed(e: &Env, dir: &Path) -> bool {
    let dir = at(dir, "");
    if home_dirs(e).contains(&dir) {
        return true;
    }
    let in_work_tree = || dir.ancestors().any(|d| d.join(".git").symlink_metadata().is_ok());
    !e.home.as_os_str().is_empty() && dir.starts_with(at(&e.home, "")) && !in_work_tree()
}

/// Identifies the copy in <dir>/sonarless-mcp: its resolved path, and whether
/// <dir>/sonarless-mcp is a symlink to it.
fn copy_id(dir: &Path) -> (PathBuf, bool) {
    let path = slot(dir);
    let link = path.is_symlink();
    (files::real_path(&path).unwrap_or(path), link)
}

// --- the registry ---

/// The skills directories holding a copy of the skill that sonarless-mcp installed or
/// adopted, and the version every copy it keeps up to date was last synced to.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Registry {
    /// The version of the last sync that rewrote every copy.
    #[serde(skip_serializing_if = "String::is_empty")]
    synced: String,
    /// Absolute skills directories; each holds <dir>/sonarless-mcp.
    #[serde(deserialize_with = "null_is_empty")]
    pub dirs: Vec<PathBuf>,
    #[serde(skip)]
    path: PathBuf,
    /// `open` recorded copies its file does not list.
    #[serde(skip)]
    adopted: bool,
}

/// Older versions wrote an empty list as null.
fn null_is_empty<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<PathBuf>, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

fn registry_dir(e: &Env) -> Result<PathBuf> {
    match &e.config_dir {
        Some(dir) => Ok(dir.clone()),
        None => Ok(crate::config::user_dirs()?.0),
    }
}

/// What a sync did to one skill copy.
#[derive(Clone, Debug)]
pub struct SyncResult {
    /// updated, kept, ...
    pub action: String,
    pub path: String,
    pub version: String,
    /// Why a copy could not be rewritten.
    pub error: Option<String>,
}

/// Rewritten at the version.
pub const UPDATED: &str = "updated";
/// Missing or replaced by something else; forgotten.
pub const DROPPED: &str = "dropped";
/// A repository copy; left as it is.
pub const MANUAL: &str = "manual";
/// A newer sonarless-mcp's copy; left as it is (a forced sync rewrites it).
pub const KEPT: &str = "kept";
/// Could not be rewritten; still recorded.
pub const FAILED: &str = "failed";

impl Registry {
    /// Reads the registry and adopts every home-level skills directory that holds the
    /// sonarless-mcp skill but is not recorded: a copy installed before the registry
    /// existed, by another tool such as `npx skills add`, or into a directory an older
    /// sonarless-mcp did not know. It never adopts a directory holding a user's skill,
    /// and never re-creates a deleted copy. While the file does not exist yet, the
    /// synced version is the newest among the adopted copies. `save` then writes what
    /// was adopted (see `dirty`).
    pub fn open(e: &Env) -> Result<Self> {
        let path = registry_dir(e)?.join(REGISTRY_FILE);
        let (mut r, existed) = match fs::read(&path) {
            Ok(text) => {
                let r = serde_json::from_slice(&text).with_context(|| format!("reading {}", path.display()))?;
                (r, true)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (Self::default(), false),
            Err(err) => return Err(io_error("open", &path, &err)),
        };
        r.path = path;
        for dir in home_dirs(e) {
            if owner(&dir) == Owner::Us && r.record(&dir) {
                r.adopted = true;
            }
        }
        if !existed {
            // Copies written before sonarless-mcp kept a stamp count as synced to the
            // newest of them, so an older sonarless-mcp never rewrites them.
            for copy in r.copies(e, "") {
                if is_release(&copy.version) && (r.synced.is_empty() || newer(&copy.version, &r.synced)) {
                    r.synced = copy.version;
                }
            }
        }
        Ok(r)
    }

    /// Whether the registry holds anything its file does not: copies `open` adopted.
    pub fn dirty(&self) -> bool {
        self.adopted
    }

    /// Writes the registry atomically, so a concurrent reader sees the old file or the
    /// new one, never a torn one.
    pub fn save(&mut self) -> Result<()> {
        let text = json::to_string_pretty(self) + "\n";
        files::write_private(&self.path, text.as_bytes()).map_err(|e| io_error("open", &self.path, &e))?;
        self.adopted = false;
        Ok(())
    }

    /// Adds the skills directory `dir`, made absolute, and reports whether the
    /// registry changed. Directories whose copy is the same one (one copy symlinked
    /// into several directories) are recorded once; the directory holding the copy
    /// itself is preferred over one holding a link to it.
    pub fn record(&mut self, dir: &Path) -> bool {
        let Ok(dir) = absolute(dir) else { return false };
        if self.dirs.contains(&dir) {
            return false;
        }
        let (id, link) = copy_id(&dir);
        for recorded in &mut self.dirs {
            let (other, other_link) = copy_id(recorded);
            if other == id {
                let better = other_link && !link;
                if better {
                    *recorded = dir;
                }
                return better;
            }
        }
        self.dirs.push(dir);
        true
    }

    /// Removes `dir`, made absolute, and reports whether it was recorded.
    pub fn forget(&mut self, dir: &Path) -> bool {
        let Ok(dir) = absolute(dir) else { return false };
        let before = self.dirs.len();
        self.dirs.retain(|d| *d != dir);
        self.dirs.len() != before
    }

    /// Every recorded copy, compared with `version`.
    pub fn copies(&self, e: &Env, version: &str) -> Vec<SkillCopy> {
        self.dirs.iter().map(|d| inspect(e, d, version)).collect()
    }

    /// Rewrites every managed copy at `version` and forgets every recorded directory
    /// whose copy is gone or holds something else: a missing copy is never re-created.
    /// Copies in repositories are left alone, and so are those a newer sonarless-mcp
    /// wrote unless `force`. When every managed copy was rewritten, the synced version
    /// becomes `version`, unless it already names a newer one. Reports what it did per
    /// directory; the caller saves the registry when `same_as` says it changed.
    pub fn sync(&mut self, e: &Env, version: &str, force: bool) -> Vec<SyncResult> {
        let mut rewritten = HashSet::new();
        let mut keep = vec![];
        let mut results = vec![];
        for copy in self.copies(e, version) {
            let mut result = SyncResult {
                action: String::new(),
                path: copy.path.to_string_lossy().into(),
                version: copy.version,
                error: None,
            };
            let action = if copy.state == State::Missing {
                DROPPED
            } else if !copy.managed {
                MANUAL
            } else if copy.state == State::Newer && !force {
                KEPT
            } else {
                let (id, _) = copy_id(&copy.dir);
                let written = if rewritten.contains(&id) {
                    Ok(())
                } else {
                    install_dir(&copy.dir, version).map(drop)
                };
                match written {
                    Ok(()) => {
                        rewritten.insert(id);
                        result.version = version.into();
                        UPDATED
                    }
                    Err(err) => {
                        result.error = Some(format!("{err:#}"));
                        FAILED
                    }
                }
            };
            if action != DROPPED {
                keep.push(copy.dir);
            }
            result.action = action.into();
            results.push(result);
        }
        self.dirs = keep;
        let complete = results.iter().all(|r| r.error.is_none());
        if complete && (force || !newer(&self.synced, version)) {
            self.synced = version.into();
        }
        results
    }

    /// Whether two registries record the same thing.
    pub fn same_as(&self, other: &Self) -> bool {
        self.synced == other.synced && self.dirs == other.dirs
    }

    /// Whether the binary at `version` should rewrite the recorded copies: it is a
    /// release, no managed copy is newer than it, and it is newer than the version they
    /// were last synced to or a managed copy is stale (one adopted after that sync,
    /// say).
    fn sync_due(&self, e: &Env, version: &str) -> bool {
        if self.dirs.is_empty() || !is_release(version) {
            return false;
        }
        let mut copies = self.copies(e, version);
        copies.retain(|c| c.managed);
        let any = |state| copies.iter().any(|c| c.state == state);
        !any(State::Newer) && (any(State::Stale) || !is_release(&self.synced) || newer(version, &self.synced))
    }
}

/// `dir` in the working directory, without "." and ".." elements.
pub fn absolute(dir: &Path) -> io::Result<PathBuf> {
    if dir.is_absolute() {
        return Ok(at(dir, ""));
    }
    Ok(at(&std::env::current_dir()?.join(dir), ""))
}

/// Takes the registry lock, waiting up to `wait` for another process to release it.
/// None when it cannot be taken (busy past `wait`, or a read-only config dir); the
/// caller then goes on without it (commands) or skips its work (the background
/// refresh, which does not wait).
pub fn lock(e: &Env, wait: Duration) -> Option<files::Lock> {
    let dir = registry_dir(e).ok()?;
    files::create_private_dir(&dir).ok()?;
    let _ = files::create_new(&dir.join(LOCK_FILE), 0o600); // it exists after the first time
    let deadline = Instant::now() + wait;
    loop {
        match files::try_lock(&dir, LOCK_FILE) {
            Ok(Some(lock)) => return Some(lock),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => return None,
        }
    }
}

/// Adds `dirs` to the registry and stamps it with the version just written, so an
/// older sonarless-mcp never rewrites these copies. Best-effort: the skill is installed
/// either way, and a registry that cannot be written only means the copies are not
/// kept up to date.
pub fn record(e: &Env, dirs: &[PathBuf], version: &str) {
    if dirs.is_empty() {
        return;
    }
    let _lock = lock(e, LOCK_WAIT);
    let Ok(mut r) = Registry::open(e) else { return };
    let mut changed = r.dirty() || r.synced != version;
    r.synced = version.into();
    for dir in dirs {
        changed |= r.record(dir);
    }
    if changed {
        let _ = r.save();
    }
}

/// Removes `dir` from the registry. Best-effort, like `record`.
fn forget(e: &Env, dir: &Path) {
    let _lock = lock(e, LOCK_WAIT);
    let Ok(mut r) = Registry::open(e) else { return };
    if r.forget(dir) || r.dirty() {
        let _ = r.save();
    }
}

/// Keeps the skill copies in the home directory at the running version, so an upgrade
/// never leaves an older skill behind, and returns what it did per copy (nothing when
/// no sync was due). It never prints and is best-effort.
///
/// It adopts unrecorded copies in the home-level skills directories. When this binary
/// is a release, no managed copy is newer than it, and it is newer than the version the
/// copies were last synced to or some managed copy is older than it, it takes the
/// registry lock without waiting and rewrites every managed copy: a copy the user
/// deleted is forgotten, never re-created, a copy in a repository is left for
/// `sonarless-mcp skill install --dir`, and a copy a newer sonarless-mcp wrote is never
/// rewritten. Development builds write no copy, so two binaries on PATH never undo each
/// other.
pub fn refresh_skills() -> Vec<SyncResult> {
    refresh(&Env::real(), crate::version(), Duration::ZERO).unwrap_or_default()
}

fn refresh(e: &Env, version: &str, wait: Duration) -> Option<Vec<SyncResult>> {
    let mut r = Registry::open(e).ok()?;
    if r.dirty() {
        let _ = r.save();
    }
    if !r.sync_due(e, version) {
        return None;
    }
    let _lock = lock(e, wait)?;
    // Another sonarless-mcp may have synced between the first read and the lock.
    let mut r = Registry::open(e).ok().filter(|r| r.sync_due(e, version))?;
    let before = r.clone();
    let results = r.sync(e, version, false);
    if !r.same_as(&before) {
        let _ = r.save();
    }
    Some(results)
}

#[cfg(test)]
mod tests {
    use super::super::tests::Home;
    use super::*;

    fn version_in(dir: &Path) -> String {
        version_of(&fs::read_to_string(skill_file(dir)).unwrap())
    }

    fn write_own_skill(dir: &Path) {
        fs::create_dir_all(slot(dir)).unwrap();
        fs::write(skill_file(dir), "my own notes").unwrap();
    }

    fn untouched(dir: &Path) -> bool {
        fs::read_to_string(skill_file(dir)).unwrap() == "my own notes"
    }

    fn updated(e: &Env, version: &str) -> usize {
        // A process another test starts holds a copy of our lock until it runs.
        let results = refresh(e, version, LOCK_WAIT).unwrap_or_default();
        results.iter().filter(|r| r.action == UPDATED).count()
    }

    /// Copies at an older, the same and a newer version than 2.0.0, and a deleted one.
    struct Copies {
        h: Home,
        stale: PathBuf,
        current: PathBuf,
        newer: PathBuf,
        missing: PathBuf,
    }

    fn copies() -> Copies {
        let h = Home::new("linux");
        let c = Copies {
            stale: Client::Claude.skill_dir(&h.env),
            current: agents_dir(&h.env),
            newer: Client::Cursor.legacy_skill_dir(&h.env).unwrap(),
            missing: Client::Opencode.legacy_skill_dir(&h.env).unwrap(),
            h,
        };
        let versions = [
            (&c.stale, "1.0.0"),
            (&c.current, "2.0.0"),
            (&c.newer, "3.0.0"),
            (&c.missing, "2.0.0"),
        ];
        for (dir, version) in versions {
            install_dir(dir, version).unwrap();
        }
        record(&c.h.env, &versions.map(|(dir, _)| dir.clone()), "1.0.0");
        fs::remove_dir_all(slot(&c.missing)).unwrap();
        c
    }

    #[test]
    fn a_rendered_skill_carries_its_version() {
        for skill in [
            SKILL_MD.to_owned(),
            SKILL_MD.replace("\r\n", "\n").replace('\n', "\r\n"),
        ] {
            let text = stamp(&skill, "1.2.3");
            assert_eq!(version_of(&text), "1.2.3");
            assert!(text.starts_with("---\nname: sonarless-mcp\n") && !text.contains('\r'));
            assert!(text.contains("\nmetadata:\n  version: \"1.2.3\"\n---\n") && text.contains(SKILL_MARKER));
        }
        assert_eq!(version_of(SKILL_MD), "");
        assert_eq!(version_of("---\nmetadata:\n  a: b\n  version: '1.0'\n---\n"), "1.0");
    }

    #[test]
    fn copies_are_compared_with_a_version() {
        let c = copies();
        let r = Registry::open(&c.h.env).unwrap();
        let state = |dir: &PathBuf| {
            let found = r.copies(&c.h.env, "2.0.0").into_iter().find(|x| x.dir == *dir).unwrap();
            assert!(found.managed);
            found.state
        };
        assert_eq!(
            [&c.stale, &c.current, &c.newer, &c.missing].map(state),
            [State::Stale, State::Current, State::Newer, State::Missing]
        );
    }

    #[test]
    fn a_sync_keeps_a_newer_copy_unless_forced_and_forgets_a_missing_one() {
        let c = copies();
        let mut r = Registry::open(&c.h.env).unwrap();
        let actions = |results: Vec<SyncResult>| results.into_iter().map(|r| r.action).collect::<Vec<_>>();
        assert_eq!(
            actions(r.sync(&c.h.env, "2.0.0", false)),
            [UPDATED, UPDATED, KEPT, DROPPED]
        );
        assert_eq!(
            (version_in(&c.stale), version_in(&c.newer)),
            ("2.0.0".into(), "3.0.0".into())
        );
        assert_eq!((r.dirs.len(), r.synced.as_str()), (3, "2.0.0"));
        assert!(!slot(&c.missing).exists(), "a missing copy was re-created");

        assert_eq!(actions(r.sync(&c.h.env, "2.0.0", true)), [UPDATED, UPDATED, UPDATED]);
        assert_eq!(version_in(&c.newer), "2.0.0");
    }

    #[test]
    fn a_refresh_never_rewrites_a_newer_copy_and_runs_once() {
        let c = copies();
        assert_eq!(updated(&c.h.env, "2.0.0"), 0);
        assert_eq!(version_in(&c.newer), "3.0.0");
        fs::remove_dir_all(slot(&c.newer)).unwrap();
        assert_eq!(updated(&c.h.env, "dev"), 0, "a dev build writes no copy");
        assert_eq!(updated(&c.h.env, "2.0.0"), 2);
        assert_eq!(version_in(&c.stale), "2.0.0");
        assert_eq!(updated(&c.h.env, "2.0.0"), 0);
    }

    #[test]
    fn a_refresh_skips_its_work_while_another_process_syncs() {
        let h = Home::new("linux");
        install_dir(&agents_dir(&h.env), "1.0.0").unwrap();
        let held = lock(&h.env, Duration::ZERO).unwrap();
        assert!(refresh(&h.env, "2.0.0", Duration::ZERO).is_none());
        drop(held);
        assert_eq!(updated(&h.env, "2.0.0"), 1);
    }

    #[test]
    fn unrecorded_copies_are_adopted_and_a_users_skill_never() {
        let h = Home::new("linux");
        let (claude, agents) = (Client::Claude.skill_dir(&h.env), agents_dir(&h.env));
        install_dir(&claude, "1.0.0").unwrap();
        install_dir(&agents, "1.5.0").unwrap();
        let own = Client::Codex.legacy_skill_dir(&h.env).unwrap();
        write_own_skill(&own);
        let mut r = Registry::open(&h.env).unwrap();
        assert!(r.dirty());
        assert_eq!((r.dirs.len(), r.synced.as_str()), (2, "1.5.0"));
        r.save().unwrap();
        assert!(!Registry::open(&h.env).unwrap().dirty());

        // The version that synced the registry still updates a stale copy adopted later.
        assert_eq!(updated(&h.env, "1.5.0"), 2);
        fs::remove_dir_all(slot(&agents)).unwrap();
        assert_eq!(updated(&h.env, "1.6.0"), 1);
        assert!(!slot(&agents).exists(), "a deleted copy was re-created");
        let r = Registry::open(&h.env).unwrap();
        assert_eq!((r.dirs, r.synced.as_str()), (vec![claude], "1.6.0"));
        assert!(untouched(&own));
    }

    #[cfg(unix)] // the paths in it are
    #[test]
    fn a_registry_go_wrote_is_read_and_written_back_byte_for_byte() {
        let h = Home::new("linux");
        let dir = h.dir.path().join("a&b");
        install_dir(&dir, "1.0.0").unwrap();
        let file = h.env.config_dir.clone().unwrap().join(REGISTRY_FILE);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let text = format!(
            "{{\n  \"synced\": \"1.0.0\",\n  \"dirs\": [\n    \"{}/a\\u0026b\"\n  ]\n}}\n",
            h.dir.path().display()
        );
        fs::write(&file, &text).unwrap();
        let mut r = Registry::open(&h.env).unwrap();
        assert_eq!((&r.dirs, r.dirty()), (&vec![dir], false));
        r.save().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), text);

        r.dirs.clear();
        r.synced.clear();
        r.save().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "{\n  \"dirs\": []\n}\n");
        fs::write(&file, "{\"dirs\":null}").unwrap();
        assert!(Registry::open(&h.env).unwrap().dirs.is_empty());
    }

    #[test]
    fn a_copy_in_a_repository_changes_only_by_hand() {
        let h = Home::new("linux");
        let dir = at(&h.env.home, "src/app/.claude/skills");
        fs::create_dir_all(at(&h.env.home, "src/app/.git")).unwrap();
        install_dir(&dir, "1.0.0").unwrap();
        assert!(!managed(&h.env, &dir) && managed(&h.env, &at(&h.env.home, "skills")));
        record(&h.env, std::slice::from_ref(&dir), "1.0.0");
        let results = Registry::open(&h.env).unwrap().sync(&h.env, "2.0.0", false);
        assert_eq!((results.len(), results[0].action.as_str()), (1, MANUAL));
        assert_eq!(version_in(&dir), "1.0.0");
    }

    #[test]
    fn a_sync_never_lowers_the_synced_version() {
        let h = Home::new("linux");
        let dir = agents_dir(&h.env);
        install_dir(&dir, "1.0.0").unwrap();
        record(&h.env, &[dir], "2.0.0");
        let mut r = Registry::open(&h.env).unwrap();
        r.sync(&h.env, "1.5.0", false);
        assert_eq!(r.synced, "2.0.0");
        r.sync(&h.env, "1.5.0", true);
        assert_eq!(r.synced, "1.5.0");
    }

    #[cfg(unix)]
    #[test]
    fn one_copy_linked_into_several_directories_is_recorded_and_updated_once() {
        let h = Home::new("linux");
        let (real, linked) = (agents_dir(&h.env), Client::Claude.skill_dir(&h.env));
        install_dir(&real, "1.0.0").unwrap();
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(slot(&real), slot(&linked)).unwrap();
        let mut r = Registry::default();
        assert!(r.record(&linked) && r.record(&real) && !r.record(&linked));
        assert_eq!(r.dirs, std::slice::from_ref(&real));
        assert!(uninstall_dir(&linked).unwrap());
        assert!(!slot(&linked).is_symlink() && skill_file(&real).exists());
    }

    #[test]
    fn a_users_skill_is_refused() {
        let h = Home::new("linux");
        let dir = Client::Claude.skill_dir(&h.env);
        write_own_skill(&dir);
        assert!(uninstall_dir(&dir).unwrap_err().is::<Foreign>());
        assert!(install_dir(&dir, "1.0.0").unwrap_err().is::<Foreign>());
        assert_eq!(Client::Claude.install_skill(&h.env, "1.0.0").unwrap(), None);
        Client::Claude.remove_skill(&h.env).unwrap();
        assert!(untouched(&dir));
    }

    #[test]
    fn an_install_retires_the_clients_legacy_copy() {
        let h = Home::new("linux");
        let codex = Client::Codex.legacy_skill_dir(&h.env).unwrap();
        install_dir(&codex, "1.0.0").unwrap();
        record(&h.env, std::slice::from_ref(&codex), "1.0.0");
        let own = Client::Cursor.legacy_skill_dir(&h.env).unwrap();
        write_own_skill(&own);
        let shared = agents_dir(&h.env);
        for c in [Client::Codex, Client::Cursor] {
            assert_eq!(c.install_skill(&h.env, "2.0.0").unwrap(), Some(skill_file(&shared)));
        }
        assert!(!slot(&codex).exists() && untouched(&own));
        assert_eq!(Registry::open(&h.env).unwrap().dirs, [shared]);
    }

    #[test]
    fn the_shared_copy_stays_while_another_client_reads_it() {
        let h = Home::new("linux");
        let file = Client::Codex.install_skill(&h.env, "2.0.0").unwrap().unwrap();
        let cursor = h.write(
            ".cursor/mcp.json",
            r#"{"mcpServers":{"sonarqube":{"command":"/bin/sonarless-mcp"}}}"#,
        );
        Client::Codex.remove_skill(&h.env).unwrap();
        assert!(file.exists());
        fs::remove_file(cursor).unwrap();
        Client::Codex.remove_skill(&h.env).unwrap();
        assert!(!file.exists() && Registry::open(&h.env).unwrap().dirs.is_empty());
    }
}
