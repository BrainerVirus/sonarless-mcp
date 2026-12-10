package testenv_test

import (
	"errors"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/testenv"
)

func TestMain(m *testing.M) { os.Exit(testenv.Guard(m)) }

func TestEveryTrapFailsLoudly(t *testing.T) {
	for _, name := range testenv.Traps {
		t.Run(name, func(t *testing.T) {
			out, err := exec.Command(name, "rm", "-f", "sonarless-server").CombinedOutput()
			var exit *exec.ExitError
			if !errors.As(err, &exit) || exit.ExitCode() != testenv.TrapExit {
				t.Fatalf("%s exited with %v, want status %d", name, err, testenv.TrapExit)
			}
			if want := testenv.TrapMarker + " " + name + " rm -f sonarless-server"; !strings.Contains(string(out), want) {
				t.Errorf("output %q lacks %q", out, want)
			}
		})
	}
}

func TestTheRealInstallIsOutOfReach(t *testing.T) {
	real, _ := os.UserHomeDir()
	home := os.Getenv("SONARLESS_HOME")
	if !strings.HasPrefix(home, os.TempDir()) {
		t.Errorf("SONARLESS_HOME = %q, want a temp dir", home)
	}
	if !strings.HasPrefix(real, os.TempDir()) {
		t.Errorf("home = %q, want a temp dir", real)
	}
	if i := os.Getenv("SONARLESS_INSTANCE"); !strings.HasPrefix(i, "gotest") {
		t.Errorf("SONARLESS_INSTANCE = %q, want a test instance", i)
	}
	for _, k := range []string{"SONARLESS_SERVER_PORT", "SONARLESS_MCP_PORT", "SONARLESS_GATEWAY_PORT"} {
		if p := os.Getenv(k); p == "" || p == "9234" || p == "9000" || p == "8080" {
			t.Errorf("%s = %q, want a closed test port", k, p)
		}
	}
	if h := os.Getenv("DOCKER_HOST"); !strings.HasSuffix(h, "no-docker.sock") {
		t.Errorf("DOCKER_HOST = %q", h)
	}
}

// TestEveryPackageIsGuarded fails when a package under internal/ has tests
// but no TestMain calling Guard.
func TestEveryPackageIsGuarded(t *testing.T) {
	guarded := map[string]bool{}
	tested := map[string]bool{}
	err := filepath.WalkDir("..", func(p string, d os.DirEntry, err error) error {
		if err != nil || d.IsDir() || !strings.HasSuffix(p, "_test.go") {
			return err
		}
		dir := filepath.Dir(p)
		tested[dir] = true
		b, err := os.ReadFile(p)
		if err != nil {
			return err
		}
		if strings.Contains(string(b), "testenv.Guard(m)") {
			guarded[dir] = true
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(tested) < 10 {
		t.Fatalf("found tests in %d packages, want all of internal/", len(tested))
	}
	for dir := range tested {
		if !guarded[dir] {
			t.Errorf("%s has tests but no TestMain calling testenv.Guard(m)", dir)
		}
	}
}

func TestTheRealPortsAreUnreachable(t *testing.T) {
	for _, p := range testenv.DefaultPorts {
		resp, err := http.Get("http://127.0.0.1:" + p + "/api/system/status")
		if err == nil {
			resp.Body.Close()
		}
		if err == nil || !strings.Contains(err.Error(), testenv.ReachMarker) {
			t.Errorf("GET on port %s: %v, want the guard's %q", p, err, testenv.ReachMarker)
		}
	}
}

// A test binary that starts itself again (os.Executable() as a detached
// `serve`, say) exits at once with TrapExit instead of re-running the suite.
func TestTheTestBinaryRefusesToRunAgain(t *testing.T) {
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(self, "serve")
	cmd.Env = append(os.Environ(), "SL_TEST_STOP_CHILD=1") // ends an unfixed child before it recurses
	out, err := cmd.CombinedOutput()
	var exit *exec.ExitError
	if !errors.As(err, &exit) || exit.ExitCode() != testenv.TrapExit {
		t.Fatalf("the test binary run as `serve` exited with %v, want status %d; output:\n%s", err, testenv.TrapExit, out)
	}
	if want := testenv.SelfMarker + " serve"; !strings.Contains(string(out), want) {
		t.Errorf("output %q lacks %q", out, want)
	}
}

// A test that runs its own binary on purpose (a fake helper) opts in.
func TestSelfExecOKLetsATestRunItsBinary(t *testing.T) {
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(self, "-test.run=^$")
	cmd.Env = append(os.Environ(), testenv.SelfExecOK+"=1")
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("opted-in re-run failed: %v\n%s", err, out)
	}
}
