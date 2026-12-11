package cli

import (
	"bytes"
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/project"
)

// projectWithPort is a git project holding a .sonarless.env that sets a valid
// SONARLESS_SERVER_PORT, the working directory, with warnings captured.
func projectWithPort(t *testing.T) (dir string, warned *bytes.Buffer) {
	t.Helper()
	t.Setenv("SONARLESS_HOME", t.TempDir())
	unsetenv(t, "SONARLESS_SERVER_PORT", "SONARLESS_MCP_PORT", "SONARLESS_GATEWAY_PORT")
	dir = t.TempDir()
	if err := os.Mkdir(filepath.Join(dir, ".git"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, ".sonarless.env"), []byte("SONARLESS_SERVER_PORT=9300\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	t.Chdir(dir)
	warned = &bytes.Buffer{}
	oldOut := warnOut
	warnOut = warned
	resetWarnings()
	t.Cleanup(func() { warnOut = oldOut; resetWarnings() })
	return dir, warned
}

// Given a valid port in the project's .sonarless.env, when any command loads
// the config (a project command or a machine-wide one, several times), then
// one warning names the file and the setting and says how to set it.
func TestGivenAPortInTheProjectFileWhenACommandLoadsThenItWarnsOnce(t *testing.T) {
	for _, withProject := range []bool{true, false} {
		dir, warned := projectWithPort(t)
		for range 3 {
			e, err := load("", withProject)
			if err != nil {
				t.Fatal(err)
			}
			if got := e.cfg.Get("SONARLESS_SERVER_PORT"); got != "9234" {
				t.Errorf("SONARLESS_SERVER_PORT = %q, want the machine-wide default", got)
			}
		}
		got := warned.String()
		if n := strings.Count(got, "warning:"); n != 1 {
			t.Errorf("withProject=%v: %d warnings, want 1: %q", withProject, n, got)
		}
		for _, want := range []string{filepath.Join(dir, ".sonarless.env"), "SONARLESS_SERVER_PORT=9300", "ports are machine-wide", "sonarless-mcp config set SONARLESS_SERVER_PORT 9300"} {
			if !strings.Contains(got, want) {
				t.Errorf("withProject=%v: warning %q lacks %q", withProject, got, want)
			}
		}
	}
}

// Doctor reports a port in the project file as a warn check with its fix.
func TestDoctorWarnsOnAPortInTheProjectFile(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, ".sonarless.env"), []byte("SONARLESS_MCP_PORT=9400\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	d.project = &project.Project{Root: dir, Key: "acme", KeySource: "test"}
	c := findCheck(t, collectDoctor(context.Background(), d), "config.project")
	wantCheck(t, c, checkWarn, "SONARLESS_MCP_PORT=9400 is ignored: ports are machine-wide", "sonarless-mcp config set SONARLESS_MCP_PORT 9400")

	clean := t.TempDir()
	d.project = &project.Project{Root: clean, Key: "acme", KeySource: "test"}
	for _, c := range collectDoctor(context.Background(), d).Checks {
		if c.ID == "config.project" {
			t.Errorf("a project file without machine-wide settings reported %+v", c)
		}
	}
}
