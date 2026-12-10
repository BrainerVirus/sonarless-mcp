package scan

import (
	"errors"
	"os"
	"path/filepath"
	"testing"
)

// repo lays out a fake repository under a fresh temp dir: files maps
// relative paths to contents ("/" suffix: a directory).
func repo(t *testing.T, files map[string]string) string {
	t.Helper()
	root := t.TempDir()
	if _, _, inRepo := findDotGit(root); inRepo {
		t.Skip("the temp dir is inside a git repository")
	}
	for rel, body := range files {
		p := filepath.Join(root, filepath.FromSlash(rel))
		if rel[len(rel)-1] == '/' {
			if err := os.MkdirAll(p, 0o755); err != nil {
				t.Fatal(err)
			}
			continue
		}
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(body), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	return root
}

func TestSCMIsOffOnlyWhenTheScannerCannotReadIt(t *testing.T) {
	cases := []struct {
		name      string
		files     map[string]string
		scan      string // directory scanned, relative to the layout's root
		container bool
		noGit     bool
		want      string // "" = SCM stays on
	}{
		{"no repository", map[string]string{"src/": ""}, ".", true, false, "not a git repository"},
		{"repository at the scanned root, container", map[string]string{".git/HEAD": "ref"}, ".", true, false, ""},
		{"repository at the scanned root, host build", map[string]string{".git/HEAD": "ref"}, ".", false, false, ""},
		{"module of a repository, container", map[string]string{".git/HEAD": "ref", "mod/": ""}, "mod", true, false,
			"the git root is above the scanned directory, outside the scanner container"},
		{"module of a repository, host build", map[string]string{".git/HEAD": "ref", "mod/": ""}, "mod", false, false, ""},
		{"shallow clone", map[string]string{".git/HEAD": "ref", ".git/shallow": "abc"}, ".", true, false, "shallow clone, no blame data"},
		{"worktree, container", map[string]string{"main/.git/worktrees/wt/HEAD": "ref", "wt/.git": "gitdir: ../main/.git/worktrees/wt"}, "wt", true, false,
			"a worktree's or submodule's git data lives outside the scanner container"},
		{"worktree, host build", map[string]string{"main/.git/worktrees/wt/HEAD": "ref", "main/.git/worktrees/wt/commondir": "../..",
			"wt/.git": "gitdir: ../main/.git/worktrees/wt"}, "wt", false, false, ""},
		{"worktree of a shallow clone, host build", map[string]string{"main/.git/shallow": "abc", "main/.git/worktrees/wt/commondir": "../..",
			"wt/.git": "gitdir: ../main/.git/worktrees/wt"}, "wt", false, false, "shallow clone, no blame data"},
		{"git missing, host build", map[string]string{".git/HEAD": "ref"}, ".", false, true, "git is not on PATH"},
		{"git missing, container", map[string]string{".git/HEAD": "ref"}, ".", true, true, ""},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			root := repo(t, c.files)
			orig := lookGit
			lookGit = func() error {
				if c.noGit {
					return errors.New("not found")
				}
				return nil
			}
			t.Cleanup(func() { lookGit = orig })
			if got := scmOff(filepath.Join(root, c.scan), c.container); got != c.want {
				t.Errorf("scmOff = %q, want %q", got, c.want)
			}
		})
	}
}
