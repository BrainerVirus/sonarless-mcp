package scan

import (
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
)

// scmDisabled is the analysis property that turns SCM (git blame) off.
const scmDisabled = "sonar.scm.disabled"

// lookGit finds git on PATH; a variable so tests can hide it.
var lookGit = func() error { _, err := exec.LookPath("git"); return err }

// scmOff returns why the scanner cannot read SCM data for a scan of root,
// or "" when it can. container is true when the scanner runs in a container
// that mounts only root. It reads the repository's files and never runs git,
// so it is cheap and works the same on every OS.
func scmOff(root string, container bool) string {
	top, dotGit, ok := findDotGit(root)
	if !ok {
		return "not a git repository"
	}
	fi, err := os.Stat(dotGit)
	if err != nil {
		return "not a git repository"
	}
	if container && !samePath(top, root) {
		return "the git root is above the scanned directory, outside the scanner container"
	}
	gitDir := dotGit
	if !fi.IsDir() { // a worktree or submodule: ".git" names the real git dir
		if container {
			return "a worktree's or submodule's git data lives outside the scanner container"
		}
		gitDir = gitDirFromFile(dotGit)
		if gitDir == "" {
			return "unreadable .git file"
		}
	}
	if shallow(gitDir) {
		return "shallow clone, no blame data"
	}
	if !container && lookGit() != nil {
		return "git is not on PATH"
	}
	return ""
}

// findDotGit walks up from dir to the first directory holding ".git".
func findDotGit(dir string) (top, dotGit string, ok bool) {
	dir, _ = filepath.Abs(dir)
	for {
		p := filepath.Join(dir, ".git")
		if _, err := os.Lstat(p); err == nil {
			return dir, p, true
		}
		parent := filepath.Dir(dir)
		if parent == dir {
			return "", "", false
		}
		dir = parent
	}
}

// gitDirFromFile reads a ".git" file ("gitdir: <path>").
func gitDirFromFile(dotGit string) string {
	b, err := os.ReadFile(dotGit)
	if err != nil {
		return ""
	}
	d, ok := strings.CutPrefix(strings.TrimSpace(string(b)), "gitdir:")
	if !ok {
		return ""
	}
	d = strings.TrimSpace(d)
	if !filepath.IsAbs(d) {
		d = filepath.Join(filepath.Dir(dotGit), d)
	}
	return d
}

// shallow reports whether the repository of gitDir is a shallow clone; a
// worktree's "shallow" file lives in the common dir.
func shallow(gitDir string) bool {
	if fileExists(filepath.Join(gitDir, "shallow")) {
		return true
	}
	b, err := os.ReadFile(filepath.Join(gitDir, "commondir"))
	if err != nil {
		return false
	}
	common := strings.TrimSpace(string(b))
	if !filepath.IsAbs(common) {
		common = filepath.Join(gitDir, common)
	}
	return fileExists(filepath.Join(common, "shallow"))
}

func samePath(a, b string) bool {
	a, _ = filepath.Abs(a)
	b, _ = filepath.Abs(b)
	if ea, err := filepath.EvalSymlinks(a); err == nil {
		a = ea
	}
	if eb, err := filepath.EvalSymlinks(b); err == nil {
		b = eb
	}
	if runtime.GOOS == "windows" {
		return strings.EqualFold(filepath.Clean(a), filepath.Clean(b))
	}
	return filepath.Clean(a) == filepath.Clean(b)
}
