package cli

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/scan"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// runScanCommand runs `sonarless-mcp scan <dir> args...` with the scan
// itself faked to end with res (or err), and returns the exit status main
// would use.
func runScanCommand(t *testing.T, dir string, res scan.Result, scanErr error, args ...string) int {
	t.Helper()
	code, _ := runScanCommandStderr(t, dir, res, scanErr, args...)
	return code
}

// runScanCommandStderr is runScanCommand that also returns what the command
// wrote to stderr.
func runScanCommandStderr(t *testing.T, dir string, res scan.Result, scanErr error, args ...string) (int, string) {
	t.Helper()
	orig := runScan
	runScan = func(context.Context, *config.Config, *sonar.Server, *project.Project, scan.Options) (scan.Result, error) {
		return res, scanErr
	}
	t.Cleanup(func() { runScan = orig })
	root := newRootCommand(context.Background())
	root.SetArgs(append([]string{"scan", dir}, args...))
	var stderr bytes.Buffer
	root.SetErr(&stderr)
	_, err := root.ExecuteC()
	return exitCode(err), stderr.String()
}

func scanCmdEnv(t *testing.T) string {
	t.Helper()
	t.Setenv("SONARLESS_HOME", t.TempDir())
	t.Setenv(config.AutoUpdate, "false")
	t.Setenv(config.FailOnGate, "")
	return t.TempDir()
}

func TestScanExitStatusFollowsTheGateOnlyWhenAsked(t *testing.T) {
	failing := scan.Result{Gate: scan.GateFailed}
	cases := []struct {
		name string
		env  string
		res  scan.Result
		args []string
		want int
	}{
		{"failing gate, no flag", "", failing, nil, 0},
		{"failing gate, --fail-on-gate", "", failing, []string{"--fail-on-gate"}, exitGateFailed},
		{"failing gate, env", "true", failing, nil, exitGateFailed},
		{"failing gate, env overridden by the flag", "true", failing, []string{"--fail-on-gate=false"}, 0},
		{"passing gate, --fail-on-gate", "", scan.Result{Gate: "OK"}, []string{"--fail-on-gate"}, 0},
		{"no gate, --fail-on-gate", "", scan.Result{Gate: "NONE"}, []string{"--fail-on-gate"}, 0},
		{"unreadable gate, --fail-on-gate", "", scan.Result{GateErr: errors.New("connection refused")}, []string{"--fail-on-gate"}, exitError},
		{"unreadable gate, no flag", "", scan.Result{GateErr: errors.New("connection refused")}, nil, 0},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			dir := scanCmdEnv(t)
			t.Setenv(config.FailOnGate, c.env)
			if got := runScanCommand(t, dir, c.res, nil, c.args...); got != c.want {
				t.Errorf("exit status %d, want %d", got, c.want)
			}
		})
	}
}

func TestScanFailOnGateFromProjectFile(t *testing.T) {
	dir := scanCmdEnv(t)
	if err := os.WriteFile(filepath.Join(dir, ".sonarless.env"), []byte(config.FailOnGate+"=true\r\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if got := runScanCommand(t, dir, scan.Result{Gate: scan.GateFailed}, nil); got != exitGateFailed {
		t.Errorf("exit status %d, want %d", got, exitGateFailed)
	}
}

func TestScanErrorExitsOneEvenWithFailOnGate(t *testing.T) {
	dir := scanCmdEnv(t)
	if got := runScanCommand(t, dir, scan.Result{}, errors.New("cli scan failed"), "--fail-on-gate"); got != exitError {
		t.Errorf("exit status %d, want %d", got, exitError)
	}
}

func TestScanVerboseFlagReachesTheScan(t *testing.T) {
	for _, c := range []struct {
		args []string
		want bool
	}{{nil, false}, {[]string{"--verbose"}, true}} {
		dir := scanCmdEnv(t)
		var got scan.Options
		orig := runScan
		runScan = func(_ context.Context, _ *config.Config, _ *sonar.Server, _ *project.Project, opt scan.Options) (scan.Result, error) {
			got = opt
			return scan.Result{Gate: "OK"}, nil
		}
		root := newRootCommand(context.Background())
		root.SetArgs(append([]string{"scan", dir}, c.args...))
		_, err := root.ExecuteC()
		runScan = orig
		if err != nil || got.Verbose != c.want {
			t.Errorf("scan %v: err %v, Verbose %v, want %v", c.args, err, got.Verbose, c.want)
		}
	}
}

func TestScanSuggestsSyncingAnUnsyncedRemote(t *testing.T) {
	failing, passing := scan.Result{Gate: scan.GateFailed}, scan.Result{Gate: "OK"}
	cases := []struct {
		name     string
		remote   bool
		syncedAt time.Duration // ago; 0 = never
		res      scan.Result
		want     string // "" = no hint
	}{
		{"Given no remote, when the gate fails, then nothing is suggested", false, 0, failing, ""},
		{"Given a remote never synced, when the gate fails, then a sync is suggested", true, 0, failing, "remote sync work` copies them from work (never synced for this project)"},
		{"Given a remote never synced, when the gate passes, then nothing is suggested", true, 0, passing, ""},
		{"Given a sync yesterday, when the gate fails, then nothing is suggested", true, 24 * time.Hour, failing, ""},
		{"Given a sync 40 days ago, when the gate fails, then a new sync is suggested", true, 40 * 24 * time.Hour, failing, "(last synced 40 days ago)"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			dir := scanCmdEnv(t)
			cfg, _, err := config.Load("")
			if err != nil {
				t.Fatal(err)
			}
			if c.remote {
				if _, err := remote.Add(cfg, remote.Remote{Name: "work", URL: "http://198.51.100.7:9000"}, "squ_0123456789abcdef"); err != nil {
					t.Fatal(err)
				}
			}
			if c.syncedAt > 0 {
				key := project.Detect(dir).Key
				if err := remote.MarkSynced(cfg, "work", key, time.Now().Add(-c.syncedAt)); err != nil {
					t.Fatal(err)
				}
			}
			_, stderr := runScanCommandStderr(t, dir, c.res, nil)
			if c.want == "" && strings.Contains(stderr, "hint:") {
				t.Errorf("unexpected hint: %s", stderr)
			}
			if c.want != "" && !strings.Contains(stderr, c.want) {
				t.Errorf("stderr %q lacks %q", stderr, c.want)
			}
		})
	}
}

func TestScanHintNamesEveryUnsyncedRemote(t *testing.T) {
	cases := []struct {
		name    string
		remotes []string
		stale   string // synced 40 days ago
		want    string
	}{
		{"Given two remotes never synced, when the gate fails, then the hint names both (by name)",
			[]string{"work", "qa"}, "",
			"`sonarless-mcp remote sync qa` copies them from qa (never synced for this project), so local scans fail on what CI fails on. " +
				"Also unsynced: work (never synced for this project).\n"},
		{"Given five unsynced remotes, when the gate fails, then three are named and the rest counted",
			[]string{"r1", "r2", "r3", "r4", "r5"}, "r1",
			"`sonarless-mcp remote sync r2` copies them from r2 (never synced for this project), so local scans fail on what CI fails on. " +
				"Also unsynced: r3 (never synced for this project), r4 (never synced for this project), +2 more.\n"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			dir := scanCmdEnv(t)
			cfg, _, err := config.Load("")
			if err != nil {
				t.Fatal(err)
			}
			for i, name := range c.remotes {
				if _, err := remote.Add(cfg, remote.Remote{Name: name, URL: fmt.Sprintf("http://198.51.100.%d:9000", i+1)}, "squ_0123456789abcdef"); err != nil {
					t.Fatal(err)
				}
			}
			if c.stale != "" {
				if err := remote.MarkSynced(cfg, c.stale, project.Detect(dir).Key, time.Now().Add(-40*24*time.Hour)); err != nil {
					t.Fatal(err)
				}
			}
			_, stderr := runScanCommandStderr(t, dir, scan.Result{Gate: scan.GateFailed}, nil)
			if !strings.Contains(stderr, c.want) {
				t.Errorf("stderr %q lacks %q", stderr, c.want)
			}
		})
	}
}
