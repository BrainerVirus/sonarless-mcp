package cli

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/sonarless-mcp/internal/clients"
	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/update"
	"github.com/BrainerVirus/sonarless-mcp/internal/update/updatetest"
)

var testNow = time.Date(2026, 11, 21, 12, 0, 0, 0, time.UTC)

// upgradeFixture isolates the upgrade command: a temp SONARLESS_HOME, a
// binary of version current in a temp dir, a fake GitHub with releases, and
// recorders instead of the skill refresh, image pull and background spawn.
type upgradeFixture struct {
	srv                    *updatetest.Server
	exe                    string
	cacheDir               string
	skills, images, spawns int
	syncs                  []string // binaries whose `skill sync` ran
	syncOut                string
	syncErr                error
	verifier               update.Verifier // nil: the embedded helper, as in production
	stdout, stderr         bytes.Buffer
}

func newUpgradeFixture(t *testing.T, current string, releases ...*updatetest.Release) *upgradeFixture {
	t.Helper()
	home := t.TempDir()
	t.Setenv("SONARLESS_HOME", home)
	unsetenv(t, config.AutoUpdate, config.UpdateNotice, "CI", "BUILD_NUMBER", "RUN_ID")
	fx := &upgradeFixture{cacheDir: filepath.Join(home, "cache")}
	s := updatetest.NewSigstore(t)
	fx.srv = updatetest.NewServer(t, s, releases...)
	// Upgrade reports the symlink-resolved path; macOS temp dirs sit behind
	// /var -> /private/var, so resolve the fixture dir the same way.
	binDir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	fx.exe = filepath.Join(binDir, "sonarless-mcp")
	if err := os.WriteFile(fx.exe, []byte("installed "+current), 0o755); err != nil {
		t.Fatal(err)
	}

	oldVersion, oldNew, oldSkills, oldImage, oldSpawn, oldSync, oldToken := version, newUpgrader, refreshSkills, refreshImage, spawnBackground, newSkillSync, releaseToken
	t.Cleanup(func() {
		version, newUpgrader, refreshSkills, refreshImage, spawnBackground, newSkillSync, releaseToken = oldVersion, oldNew, oldSkills, oldImage, oldSpawn, oldSync, oldToken
	})
	version = current
	releaseToken = func(context.Context) string { return "" } // never the gh trap
	updatetest.PretendHelper(t, true)                         // a release build
	fx.verifier = s.Verifier()
	newUpgrader = func(cfg *config.Config, log io.Writer) *update.Upgrader {
		return &update.Upgrader{
			Current:    version,
			HTTP:       fx.srv.Client(),
			APIURL:     fx.srv.URL,
			Verifier:   fx.verifier,
			Executable: func() (string, error) { return fx.exe, nil },
			GOOS:       "linux",
			GOARCH:     "amd64",
			Run:        updatetest.Runner,
			Now:        func() time.Time { return testNow },
			StatePath:  update.StatePath(cfg.CacheDir),
			Log:        log,
			Sleep:      func(context.Context, time.Duration) error { return nil },
		}
	}
	refreshSkills = func() []clients.SyncResult { fx.skills++; return nil }
	refreshImage = func(context.Context, *config.Config, io.Writer, io.Writer, string) { fx.images++ }
	spawnBackground = func(*config.Config) error { fx.spawns++; return nil }
	fx.syncOut = "updated\t/h/.claude/skills/sonarless-mcp\t1.1.0\nkept\t/h/.codex/skills/sonarless-mcp\t9.0.0\nupdated\t/h/.cursor/skills/sonarless-mcp\t1.1.0\n"
	newSkillSync = func(_ context.Context, exe string) ([]byte, error) {
		fx.syncs = append(fx.syncs, exe)
		return []byte(fx.syncOut), fx.syncErr
	}
	return fx
}

// unsetenv removes names for the test, restoring them after it.
func unsetenv(t *testing.T, names ...string) {
	t.Helper()
	for _, n := range names {
		t.Setenv(n, "")
		_ = os.Unsetenv(n)
	}
}

// run executes `sonarless-mcp <args>` with the upgrade command.
func (fx *upgradeFixture) run(args ...string) error {
	r := &cobra.Command{Use: "sonarless-mcp", SilenceUsage: true, SilenceErrors: true}
	r.AddCommand(upgradeCommand())
	r.SetArgs(args)
	r.SetOut(&fx.stdout)
	r.SetErr(&fx.stderr)
	return r.ExecuteContext(context.Background())
}

func (fx *upgradeFixture) installed(t *testing.T) string {
	t.Helper()
	b, err := os.ReadFile(fx.exe)
	if err != nil {
		t.Fatal(err)
	}
	return string(b)
}

func TestUpgradeCheck(t *testing.T) {
	for _, name := range []string{"upgrade", "update"} {
		t.Run("given `"+name+" --check` and a newer release, it prints current and latest and changes nothing", func(t *testing.T) {
			fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
			if err := fx.run(name, "--check"); err != nil {
				t.Fatal(err)
			}
			if got := fx.stdout.String(); !strings.Contains(got, "sonarless-mcp 1.1.0 is available (installed: 1.0.0)") {
				t.Errorf("stdout = %q", got)
			}
			if got := fx.installed(t); got != "installed 1.0.0" {
				t.Errorf("binary changed: %q", got)
			}
			if d := fx.srv.Downloads(); len(d) != 0 {
				t.Errorf("downloaded %v", d)
			}
			if fx.skills+fx.images+fx.spawns != 0 {
				t.Errorf("side effects: skills %d, images %d, spawns %d", fx.skills, fx.images, fx.spawns)
			}
			if entries, _ := os.ReadDir(fx.cacheDir); len(entries) != 0 {
				t.Errorf("cache written: %v", entries)
			}
		})
	}

	t.Run("given --check and the latest installed, it says up to date", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.1.0", &updatetest.Release{Version: "1.1.0"})
		if err := fx.run("upgrade", "--check"); err != nil {
			t.Fatal(err)
		}
		if got := fx.stdout.String(); got != "sonarless-mcp 1.1.0 is up to date\n" {
			t.Errorf("stdout = %q", got)
		}
	})
}

func TestUpgradeCommand(t *testing.T) {
	t.Run("given a newer signed release, it installs it and the new binary syncs the skill copies", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		if err := fx.run("upgrade"); err != nil {
			t.Fatal(err)
		}
		got := fx.stdout.String()
		if !strings.Contains(got, "Upgraded sonarless-mcp 1.0.0 to 1.1.0") || !strings.Contains(got, "updated    /h/.claude/skills/sonarless-mcp    1.1.0\n") ||
			!strings.Contains(got, "kept       /h/.codex/skills/sonarless-mcp     9.0.0\n") {
			t.Errorf("stdout = %q", got)
		}
		if got := fx.installed(t); !strings.Contains(got, "1.1.0") {
			t.Errorf("binary = %q", got)
		}
		if len(fx.syncs) != 1 || fx.syncs[0] != fx.exe {
			t.Errorf("skill sync ran with %v, want the installed %s", fx.syncs, fx.exe)
		}
		if fx.skills != 0 || fx.images != 1 {
			t.Errorf("the old binary refreshed the skill (%d); images %d", fx.skills, fx.images)
		}
	})

	t.Run("given copies from an older version, one the registry never recorded, none is left stale", func(t *testing.T) {
		e := skillTestEnv(t)
		fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		claude, agents := skillDirOf(e, "claude"), filepath.Join(e.Home, ".agents", "skills")
		for _, d := range []string{claude, agents} {
			if _, err := clients.InstallSkillDir(d, "1.0.0"); err != nil {
				t.Fatal(err)
			}
		}
		clients.RecordSkills(e, []string{claude}, "1.0.0")
		// The new binary's `skill sync`, run in process as release 1.1.0.
		newSkillSync = func(context.Context, string) ([]byte, error) {
			old := version
			version = "1.1.0"
			defer func() { version = old }()
			out, _, err := runSkill(t, "sync")
			return []byte(out), err
		}
		if err := fx.run("upgrade"); err != nil {
			t.Fatal(err)
		}
		for _, d := range clients.HomeSkillDirs(e) {
			b, err := os.ReadFile(filepath.Join(d, "sonarless-mcp", "SKILL.md"))
			if err != nil {
				continue
			}
			if v := clients.SkillVersionOf(b); v != "1.1.0" {
				t.Errorf("%s left at %s", d, v)
			}
		}
		got := fx.stdout.String()
		for _, want := range []string{
			"updated    " + filepath.Join("~", ".agents", "skills", "sonarless-mcp") + "    1.1.0\n",
			"updated    " + filepath.Join("~", ".claude", "skills", "sonarless-mcp") + "    1.1.0\n",
		} {
			if !strings.Contains(got, want) {
				t.Errorf("stdout lacks %q:\n%s", want, got)
			}
		}
	})

	t.Run("given a new release without the skill command, it says the copies refresh on its next run", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		fx.syncOut, fx.syncErr = "error: unknown command \"skill\" for \"sonarless-mcp\"\n", errors.New("exit status 1")
		if err := fx.run("upgrade"); err != nil {
			t.Fatal(err)
		}
		if got := fx.stdout.String(); !strings.Contains(got, "the agent skill copies take sonarless-mcp 1.1.0 the next time it runs") {
			t.Errorf("stdout = %q", got)
		}
		if fx.skills != 0 {
			t.Errorf("the old binary refreshed the skill (%d)", fx.skills)
		}
	})

	t.Run("given the latest is installed, this binary's own refresh runs", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.1.0", &updatetest.Release{Version: "1.1.0"})
		if err := fx.run("upgrade"); err != nil {
			t.Fatal(err)
		}
		if fx.skills != 1 || len(fx.syncs) != 0 {
			t.Errorf("skills %d, syncs %v", fx.skills, fx.syncs)
		}
	})

	t.Run("given a signature from another identity, it refuses and leaves the binary", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{
			Version: "1.1.0", Subject: "https://github.com/someone/fork/.github/workflows/release.yml@refs/heads/main",
		})
		err := fx.run("upgrade")
		if err == nil || !strings.Contains(err.Error(), "refusing to upgrade") {
			t.Fatalf("err = %v", err)
		}
		if got := fx.installed(t); got != "installed 1.0.0" {
			t.Errorf("binary changed: %q", got)
		}
	})

	t.Run("given an older unsigned release and --allow-unsigned, it installs it with a warning", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0",
			&updatetest.Release{Version: "0.8.1", Unsigned: true, Binary: func(string) []byte { return []byte("legacy 0.8.1") }},
			&updatetest.Release{Version: "1.0.0"})
		if err := fx.run("upgrade", "--version", "v0.8.1", "--allow-unsigned"); err != nil {
			t.Fatal(err)
		}
		if got := fx.stderr.String(); !strings.Contains(got, "warning: 0.8.1 has no signature") {
			t.Errorf("stderr = %q", got)
		}
		if got := fx.stdout.String(); !strings.Contains(got, "Installed sonarless-mcp 1.0.0 to 0.8.1") {
			t.Errorf("stdout = %q", got)
		}
		if len(fx.syncs) != 0 || fx.skills != 0 {
			t.Errorf("a downgrade touched the skill copies: syncs %v, refresh %d", fx.syncs, fx.skills)
		}
	})

	t.Run("given --check with --allow-unsigned, the flags are refused", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{Version: "1.0.0"})
		if err := fx.run("upgrade", "--check", "--allow-unsigned"); err == nil {
			t.Fatal("accepted --check --allow-unsigned")
		}
	})
}

func TestUpgradeBackground(t *testing.T) {
	t.Run("given a release younger than a day, it waits", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0", PublishedAt: testNow.Add(-2 * time.Hour)})
		if err := fx.run("upgrade", "--background"); err != nil {
			t.Fatal(err)
		}
		if got := fx.stdout.String(); !strings.Contains(got, "1.1.0 was published at") || !strings.Contains(got, "waiting 24h0m0s") {
			t.Errorf("stdout = %q", got)
		}
		if got := fx.installed(t); got != "installed 1.0.0" {
			t.Errorf("binary changed: %q", got)
		}
		if fx.images != 1 {
			t.Errorf("the MCP image was not refreshed (%d)", fx.images)
		}
	})

	t.Run("given a release older than a day, it installs it", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0", PublishedAt: testNow.Add(-25 * time.Hour)})
		if err := fx.run("update", "--background"); err != nil {
			t.Fatal(err)
		}
		if got := fx.installed(t); !strings.Contains(got, "1.1.0") {
			t.Errorf("binary = %q; log %q %q", got, fx.stdout.String(), fx.stderr.String())
		}
		if len(fx.syncs) != 1 || !strings.Contains(fx.stdout.String(), " updated    /h/.cursor/skills/sonarless-mcp    1.1.0\n") {
			t.Errorf("syncs %v; log %q", fx.syncs, fx.stdout.String())
		}
	})
}

func TestUpgradeRefresh(t *testing.T) {
	t.Run("given a check recorded by the command that handed it off, `upgrade --refresh` asks anyway and caches the release", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		oldHTTP, oldAPI, oldNow := noticeHTTP, noticeAPIURL, noticeNow
		t.Cleanup(func() { noticeHTTP, noticeAPIURL, noticeNow = oldHTTP, oldAPI, oldNow })
		noticeHTTP, noticeAPIURL = fx.srv.Client(), fx.srv.URL
		noticeNow = func() time.Time { return testNow }
		path := update.StatePath(fx.cacheDir)
		update.RecordAttempt(path, testNow.Add(-time.Minute))

		if err := fx.run("upgrade", "--refresh"); err != nil {
			t.Fatal(err)
		}
		s := update.ReadState(path)
		if s.LatestVersion != "1.1.0" || !s.CheckedAt.Equal(testNow) {
			t.Errorf("state = latest %q checked %v, want 1.1.0 at %v", s.LatestVersion, s.CheckedAt, testNow)
		}
		if got := fx.installed(t); got != "installed 1.0.0" {
			t.Errorf("binary changed: %q", got)
		}
		if d := fx.srv.Downloads(); len(d) != 0 {
			t.Errorf("downloaded %v", d)
		}
		if fx.skills+fx.images+fx.spawns != 0 || fx.stdout.Len() != 0 {
			t.Errorf("side effects: skills %d, images %d, spawns %d, stdout %q", fx.skills, fx.images, fx.spawns, fx.stdout.String())
		}
	})

	t.Run("given the GitHub API rate-limited, `upgrade --refresh` sends the token and caches the release from github.com", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
		oldHTTP, oldAPI, oldWeb, oldNow, oldToken := noticeHTTP, noticeAPIURL, noticeWebURL, noticeNow, releaseToken
		t.Cleanup(func() {
			noticeHTTP, noticeAPIURL, noticeWebURL, noticeNow, releaseToken = oldHTTP, oldAPI, oldWeb, oldNow, oldToken
		})
		noticeHTTP, noticeAPIURL, noticeWebURL = fx.srv.Client(), fx.srv.URL, fx.srv.URL
		noticeNow = func() time.Time { return testNow }
		const token = "gho_FAKEtokenFORtests0000000000000000" // invented
		releaseToken = func(context.Context) string { return token }
		limited := updatetest.RateLimited(testNow.Add(30 * time.Minute))
		var auth []string
		fx.srv.Handle(func(w http.ResponseWriter, r *http.Request) bool {
			if strings.HasPrefix(r.URL.Path, "/repos/") {
				auth = append(auth, r.Header.Get("Authorization"))
			} else if r.Header.Get("Authorization") != "" {
				t.Errorf("%s carried the token", r.URL.Path)
			}
			return limited(w, r)
		})

		if err := fx.run("upgrade", "--refresh"); err != nil {
			t.Fatal(err)
		}
		if len(auth) != 1 || auth[0] != "Bearer "+token {
			t.Errorf("API requests' Authorization = %q", auth)
		}
		if s := update.ReadState(update.StatePath(fx.cacheDir)); s.LatestVersion != "1.1.0" || !s.CheckedAt.Equal(testNow) {
			t.Errorf("state = latest %q checked %v", s.LatestVersion, s.CheckedAt)
		}
	})

	t.Run("given --refresh with --check, the flags are refused", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0")
		if err := fx.run("upgrade", "--refresh", "--check"); err == nil {
			t.Error("no error")
		}
	})
}

func TestAutoUpdate(t *testing.T) {
	load := func(t *testing.T) *config.Config {
		t.Helper()
		cfg, _, err := config.Load("")
		if err != nil {
			t.Fatal(err)
		}
		return cfg
	}

	t.Run("given no state, it starts the background run and records it", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0")
		cfg := load(t)
		autoUpdate(cfg)
		if fx.spawns != 1 {
			t.Fatalf("spawns = %d", fx.spawns)
		}
		if s := update.ReadState(update.StatePath(cfg.CacheDir)); s.Auto.StartedAt.IsZero() {
			t.Error("StartedAt not recorded")
		}
		autoUpdate(cfg)
		if fx.spawns != 1 {
			t.Errorf("started again at once: spawns = %d", fx.spawns)
		}
	})

	t.Run("given SONARLESS_AUTO_UPDATE=false, it starts nothing", func(t *testing.T) {
		fx := newUpgradeFixture(t, "1.0.0")
		t.Setenv(config.AutoUpdate, "false")
		autoUpdate(load(t))
		if fx.spawns != 0 {
			t.Errorf("spawns = %d", fx.spawns)
		}
	})

	t.Run("given a development build, it starts nothing", func(t *testing.T) {
		fx := newUpgradeFixture(t, "dev")
		autoUpdate(load(t))
		if fx.spawns != 0 {
			t.Errorf("spawns = %d", fx.spawns)
		}
	})
}

func TestRefreshSkillsBefore(t *testing.T) {
	n := 0
	old := refreshSkills
	refreshSkills = func() []clients.SyncResult { n++; return nil }
	t.Cleanup(func() { refreshSkills = old })
	root := newRootCommand(context.Background())
	for _, tc := range []struct {
		args []string
		runs bool
	}{
		{[]string{"status"}, true},
		{[]string{"remote", "list"}, true},
		{[]string{"skill", "sync"}, false},
		{[]string{"upgrade"}, false},
		{[]string{"version"}, false},
	} {
		cmd, _, err := root.Find(tc.args)
		if err != nil {
			t.Fatal(err)
		}
		n = 0
		refreshSkillsBefore(cmd)
		if (n == 1) != tc.runs {
			t.Errorf("%v: refreshed %d times, want run=%v", tc.args, n, tc.runs)
		}
	}
}

func TestVersionCommand(t *testing.T) {
	oldV, oldC, oldD := version, commit, date
	t.Cleanup(func() { version, commit, date = oldV, oldC, oldD })
	version, commit, date = "1.2.3", "abc1234", "2026-11-21"

	var out bytes.Buffer
	cmd := versionCommand()
	cmd.SetOut(&out)
	cmd.SetArgs([]string{"--json"})
	if err := cmd.Execute(); err != nil {
		t.Fatal(err)
	}
	var got map[string]string
	if err := json.Unmarshal(out.Bytes(), &got); err != nil {
		t.Fatalf("%v: %q", err, out.String())
	}
	for _, k := range []string{"version", "commit", "date", "go", "os", "arch"} {
		if got[k] == "" {
			t.Errorf("%s missing: %v", k, got)
		}
	}
	if got["version"] != "1.2.3" || got["commit"] != "abc1234" || got["date"] != "2026-11-21" {
		t.Errorf("got %v", got)
	}

	out.Reset()
	cmd = versionCommand()
	cmd.SetOut(&out)
	cmd.SetArgs(nil)
	if err := cmd.Execute(); err != nil {
		t.Fatal(err)
	}
	if !strings.HasPrefix(out.String(), "sonarless-mcp version 1.2.3 (2026-11-21)\ncommit abc1234\ngo") {
		t.Errorf("text = %q", out.String())
	}
}

// A build without the verifier helper (`go install`, plain `go build`) cannot
// verify a signed release, so it never tries to install one.
func TestUpgradeWithoutVerifierHelper(t *testing.T) {
	noHelper := func(t *testing.T, releases ...*updatetest.Release) *upgradeFixture {
		t.Helper()
		fx := newUpgradeFixture(t, "1.0.0", releases...)
		updatetest.PretendHelper(t, false)
		fx.verifier = nil // the embedded helper, as in production
		return fx
	}

	for _, tc := range []struct{ args, want string }{
		{"upgrade", "go install github.com/BrainerVirus/sonarless-mcp/cmd/sonarless-mcp@latest\n"},
		{"upgrade --version v1.1.0", "go install github.com/BrainerVirus/sonarless-mcp/cmd/sonarless-mcp@v1.1.0\n"},
	} {
		t.Run("given `"+tc.args+"`, it prints the go install command, changes nothing and exits 1", func(t *testing.T) {
			fx := noHelper(t, &updatetest.Release{Version: "1.1.0"})
			err := fx.run(strings.Fields(tc.args)...)
			if err == nil || !strings.Contains(err.Error(), "carries no release signature verifier") {
				t.Fatalf("err = %v, want the missing verifier refusal", err)
			}
			if !errors.Is(err, update.ErrNoVerifier) || exitCode(err) != exitError {
				t.Errorf("err = %v (exit %d), want ErrNoVerifier and exit %d", err, exitCode(err), exitError)
			}
			if got := fx.stdout.String(); got != tc.want {
				t.Errorf("stdout = %q, want %q", got, tc.want)
			}
			if got := fx.installed(t); got != "installed 1.0.0" {
				t.Errorf("binary changed: %q", got)
			}
			if d := fx.srv.Downloads(); len(d) != 0 {
				t.Errorf("downloaded %v", d)
			}
		})
	}

	// `go install` and plain `go build` stamp no version: the binary is "dev".
	t.Run("given a dev build and `upgrade`, it prints the go install command and exits 1", func(t *testing.T) {
		fx := newUpgradeFixture(t, "dev", &updatetest.Release{Version: "1.1.0"})
		updatetest.PretendHelper(t, false)
		fx.verifier = nil
		err := fx.run("upgrade")
		if !errors.Is(err, update.ErrNoVerifier) || exitCode(err) != exitError {
			t.Fatalf("err = %v (exit %d), want ErrNoVerifier and exit %d", err, exitCode(err), exitError)
		}
		if got, want := fx.stdout.String(), "go install github.com/BrainerVirus/sonarless-mcp/cmd/sonarless-mcp@latest\n"; got != want {
			t.Errorf("stdout = %q, want %q", got, want)
		}
		if d := fx.srv.Downloads(); len(d) != 0 {
			t.Errorf("downloaded %v", d)
		}
	})

	t.Run("given a due background run, autoUpdate starts nothing", func(t *testing.T) {
		fx := noHelper(t)
		cfg, _, err := config.Load("")
		if err != nil {
			t.Fatal(err)
		}
		autoUpdate(cfg)
		if fx.spawns != 0 {
			t.Errorf("spawns = %d", fx.spawns)
		}
	})

	t.Run("given `upgrade --background` and a soaked release, it installs nothing", func(t *testing.T) {
		fx := noHelper(t, &updatetest.Release{Version: "1.1.0", PublishedAt: testNow.Add(-25 * time.Hour)})
		if err := fx.run("upgrade", "--background"); err != nil {
			t.Fatal(err)
		}
		if got := fx.installed(t); got != "installed 1.0.0" {
			t.Errorf("binary changed: %q", got)
		}
		if d := fx.srv.Downloads(); len(d) != 0 {
			t.Errorf("downloaded %v", d)
		}
	})
}
