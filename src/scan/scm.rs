//! Whether the scanner can read SCM (git blame) data.
use crate::project::clean;
use std::fs;
use std::path::{Path, PathBuf};

/// The analysis property that turns SCM (git blame) off.
pub const DISABLED: &str = "sonar.scm.disabled";

/// Why the scanner cannot read SCM data for a scan of `root`, or none when it
/// can. `container` is true when the scanner runs in a container that mounts only
/// `root`. It reads the repository's files and never runs git, so it is cheap and
/// works the same on every OS.
pub fn off(root: &Path, container: bool, has_git: impl Fn() -> bool) -> Option<&'static str> {
    const NO_REPOSITORY: Option<&str> = Some("not a git repository");
    let Some(top) = git_top(root) else {
        return NO_REPOSITORY;
    };
    let dot_git = top.join(".git");
    let Ok(meta) = fs::metadata(&dot_git) else {
        return NO_REPOSITORY;
    };
    if container && !same_path(&top, root) {
        return Some("the git root is above the scanned directory, outside the scanner container");
    }
    let git_dir = if meta.is_dir() {
        dot_git
    } else if container {
        return Some("a worktree's or submodule's git data lives outside the scanner container");
    } else {
        match git_dir_from_file(&dot_git) {
            Some(dir) => dir,
            None => return Some("unreadable .git file"),
        }
    };
    if shallow(&git_dir) {
        return Some("shallow clone, no blame data");
    }
    (!container && !has_git()).then_some("git is not on PATH")
}

/// The first directory from `dir` up that holds ".git".
pub fn git_top(dir: &Path) -> Option<PathBuf> {
    clean(dir)
        .ancestors()
        .find(|d| d.join(".git").symlink_metadata().is_ok())
        .map(Into::into)
}

/// Reads the ".git" file of a worktree or submodule ("gitdir: <path>").
fn git_dir_from_file(dot_git: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(dot_git).ok()?;
    let dir = text.trim().strip_prefix("gitdir:")?.trim();
    Some(dot_git.parent()?.join(dir))
}

/// Whether the repository of `git_dir` is a shallow clone; a worktree's "shallow"
/// file lives in the common dir.
fn shallow(git_dir: &Path) -> bool {
    git_dir.join("shallow").is_file()
        || fs::read_to_string(git_dir.join("commondir"))
            .is_ok_and(|common| git_dir.join(common.trim()).join("shallow").is_file())
}

fn same_path(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| crate::files::real_path(p).unwrap_or_else(|_| clean(p));
    let (a, b) = (real(a), real(b));
    if cfg!(windows) {
        return a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase();
    }
    a == b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scm_is_off_only_when_the_scanner_cannot_read_it() {
        const HEAD: (&str, &str) = (".git/HEAD", "ref");
        const WORKTREE: (&str, &str) = ("wt/.git", "gitdir: ../main/.git/worktrees/wt");
        const COMMON: (&str, &str) = ("main/.git/worktrees/wt/commondir", "../..");
        const SHALLOW: Option<&str> = Some("shallow clone, no blame data");
        type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str, bool, bool, Option<&'a str>);
        let cases: &[Case] = &[
            // what, files, scanned directory, container, git on PATH, why off
            (
                "no repository",
                &[("src/a", "")],
                "",
                true,
                true,
                Some("not a git repository"),
            ),
            ("repository, container", &[HEAD], "", true, true, None),
            ("repository, host build", &[HEAD], "", false, true, None),
            (
                "module, container",
                &[HEAD, ("mod/a", "")],
                "mod",
                true,
                true,
                Some("the git root is above the scanned directory, outside the scanner container"),
            ),
            ("module, host build", &[HEAD, ("mod/a", "")], "mod", false, true, None),
            (
                "shallow clone",
                &[HEAD, (".git/shallow", "abc")],
                "",
                true,
                true,
                SHALLOW,
            ),
            (
                "worktree, container",
                &[COMMON, WORKTREE],
                "wt",
                true,
                true,
                Some("a worktree's or submodule's git data lives outside the scanner container"),
            ),
            ("worktree, host build", &[COMMON, WORKTREE], "wt", false, true, None),
            (
                "worktree of a shallow clone, host build",
                &[COMMON, WORKTREE, ("main/.git/shallow", "abc")],
                "wt",
                false,
                true,
                SHALLOW,
            ),
            (
                "unreadable .git file",
                &[("wt/.git", "?")],
                "wt",
                false,
                true,
                Some("unreadable .git file"),
            ),
            (
                "git missing, host build",
                &[HEAD],
                "",
                false,
                false,
                Some("git is not on PATH"),
            ),
            ("git missing, container", &[HEAD], "", true, false, None),
        ];
        for (what, files, scanned, container, has_git, want) in cases {
            let root = tempfile::tempdir().unwrap();
            for (file, text) in *files {
                let path = root.path().join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            let got = off(&root.path().join(scanned), *container, || *has_git);
            assert_eq!(got, *want, "{what}");
        }
    }
}
