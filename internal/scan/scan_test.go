package scan

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/idle"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

func scanEnv(t *testing.T) (*config.Config, *project.Project) {
	t.Helper()
	t.Setenv("SONARLESS_HOME", t.TempDir())
	t.Setenv("SONARLESS_INSTANCE", "sltest")
	t.Setenv("SONARLESS_IDLE_TIMEOUT", "0")
	cfg, _, err := config.Load("")
	if err != nil {
		t.Fatal(err)
	}
	return cfg, &project.Project{Root: t.TempDir(), Key: "app", Name: "app", Build: project.BuildCLI}
}

func fakePrepare(t *testing.T, f func(context.Context, *config.Config, *sonar.Server, *project.Project) (string, error)) {
	t.Helper()
	orig := prepare
	prepare = f
	t.Cleanup(func() { prepare = orig })
}

func TestScanRecordedWhileWaitingForTheServer(t *testing.T) {
	cfg, p := scanEnv(t)
	boom := errors.New("server did not start")
	var seen []idle.Proc
	fakePrepare(t, func(ctx context.Context, cfg *config.Config, _ *sonar.Server, _ *project.Project) (string, error) {
		seen = idle.Running(cfg, idle.KindScan)
		return "", boom
	})
	err := Run(context.Background(), cfg, &sonar.Server{Cfg: cfg, Log: io.Discard}, p, Options{Out: io.Discard})
	if !errors.Is(err, boom) {
		t.Fatalf("err %v", err)
	}
	if len(seen) != 1 || seen[0].State != idle.ScanWaiting || seen[0].Project != "app" || seen[0].Scanner != "cli" || seen[0].PID != os.Getpid() {
		t.Errorf("while waiting for the server, status saw %+v", seen)
	}
	if left := idle.Running(cfg, idle.KindScan); len(left) != 0 {
		t.Errorf("failed scan still recorded: %+v", left)
	}
}

func TestScanRecordedAsScanningUntilItEnds(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("shell-script fake docker")
	}
	cfg, p := scanEnv(t)
	fakePrepare(t, func(context.Context, *config.Config, *sonar.Server, *project.Project) (string, error) {
		return "tok", nil
	})
	// The scanner container: a fake docker that copies the scan records
	// while it "runs", then fails.
	dir := t.TempDir()
	seen := filepath.Join(dir, "seen")
	script := "#!/bin/sh\ncat '" + filepath.Join(cfg.CacheDir, "procs") + "'/scan-*.json > '" + seen + "'\nexit 1\n"
	if err := os.WriteFile(filepath.Join(dir, "docker"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))

	err := Run(context.Background(), cfg, &sonar.Server{Cfg: cfg, Log: io.Discard}, p, Options{Out: io.Discard})
	if err == nil || !strings.Contains(err.Error(), "cli scan failed") {
		t.Fatalf("err %v", err)
	}
	b, _ := os.ReadFile(seen)
	if !strings.Contains(string(b), `"state":"scanning"`) {
		t.Errorf("record while the scanner ran: %s", b)
	}
	if left, _ := filepath.Glob(filepath.Join(cfg.CacheDir, "procs", "scan-*")); len(left) != 0 {
		t.Errorf("scan records left after it ended: %v", left)
	}
}

// fakeSonar serves the two calls a scan makes after the scanner ends: the
// pending report tasks (none) and the quality gate, which answers gateStatus,
// or HTTP 500 when gateStatus is "".
func fakeSonar(t *testing.T, gateStatus string) {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/api/ce/component":
			_, _ = io.WriteString(w, `{"queue":[]}`)
		case "/api/measures/component":
			_, _ = io.WriteString(w, `{"component":{"measures":[{"metric":"bugs","value":"2"},`+
				`{"metric":"new_violations","period":{"value":"3"}},{"metric":"coverage","value":"81.5"}]}}`)
		case "/api/qualitygates/project_status":
			if gateStatus == "" {
				http.Error(w, `{"errors":[{"msg":"boom"}]}`, http.StatusInternalServerError)
				return
			}
			_, _ = io.WriteString(w, `{"projectStatus":{"status":"`+gateStatus+`"}}`)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)
	u, err := url.Parse(srv.URL)
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("SONARLESS_SERVER_PORT", u.Port())
}

// fakeScanner puts a docker on PATH that succeeds, standing in for the
// scanner container.
func fakeScanner(t *testing.T) {
	t.Helper()
	fakeDocker(t, "exit 0\n")
}

// fakeDocker puts a docker on PATH that runs body (a shell script) and
// returns the file it can write to ($ARGS names it).
func fakeDocker(t *testing.T, body string) string {
	t.Helper()
	dir := t.TempDir()
	args := filepath.Join(dir, "args")
	script := "#!/bin/sh\nARGS='" + args + "'\n" + body
	if err := os.WriteFile(filepath.Join(dir, "docker"), []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
	return args
}

func TestRunGateReturnsTheGate(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("shell-script fake docker")
	}
	for _, status := range []string{"OK", GateFailed, "NONE"} {
		t.Run(status, func(t *testing.T) {
			fakeSonar(t, status)
			cfg, p := scanEnv(t)
			fakePrepare(t, func(context.Context, *config.Config, *sonar.Server, *project.Project) (string, error) {
				return "tok", nil
			})
			fakeScanner(t)
			var out strings.Builder
			res, err := RunGate(context.Background(), cfg, &sonar.Server{Cfg: cfg, Log: io.Discard}, p, Options{Out: &out})
			if err != nil {
				t.Fatalf("a %s gate is a result, not an error: %v", status, err)
			}
			if res.Gate != status || res.GateErr != nil {
				t.Errorf("result %+v, want gate %s", res, status)
			}
			if !strings.Contains(out.String(), "Quality gate: "+status) {
				t.Errorf("output does not report the gate:\n%s", out.String())
			}
		})
	}
}

func TestRunGateReportsAnUnreadableGate(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("shell-script fake docker")
	}
	fakeSonar(t, "")
	cfg, p := scanEnv(t)
	fakePrepare(t, func(context.Context, *config.Config, *sonar.Server, *project.Project) (string, error) {
		return "tok", nil
	})
	fakeScanner(t)
	var out strings.Builder
	res, err := RunGate(context.Background(), cfg, &sonar.Server{Cfg: cfg, Log: io.Discard}, p, Options{Out: &out})
	if err != nil {
		t.Fatalf("an unreadable gate does not fail the scan: %v", err)
	}
	if res.Gate != "" || res.GateErr == nil {
		t.Errorf("result %+v, want no gate and its error", res)
	}
	if !strings.Contains(out.String(), "Quality gate: unknown (") {
		t.Errorf("output does not say the gate is unknown:\n%s", out.String())
	}
}

// A scan given another key (-D sonar.projectKey=…, e.g. in a scratch copy
// whose directory name is not the key) must wait for that project's report
// and read that project's gate: waiting on the detected key returned at once,
// before the report was processed, so agents read the previous analysis.
func TestScanWithAnOverriddenKeyWaitsForThatProjectsReport(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("shell-script fake docker")
	}
	old := pollEvery
	pollEvery = 5 * time.Millisecond
	t.Cleanup(func() { pollEvery = old })
	// Given a server still processing the report of project "ci-key"
	var mu sync.Mutex
	pending := 3 // polls until the report is processed
	var polled, gated []string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		switch r.URL.Path {
		case "/api/ce/component":
			key := r.URL.Query().Get("component")
			polled = append(polled, key)
			if key == "ci-key" && pending > 0 {
				pending--
				_, _ = io.WriteString(w, `{"queue":[{"id":"t1","status":"IN_PROGRESS"}]}`)
				return
			}
			_, _ = io.WriteString(w, `{"queue":[]}`)
		case "/api/qualitygates/project_status":
			key := r.URL.Query().Get("projectKey")
			gated = append(gated, key)
			status := "NONE"
			if key == "ci-key" && pending == 0 {
				status = "OK"
			}
			_, _ = io.WriteString(w, `{"projectStatus":{"status":"`+status+`"}}`)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)
	u, _ := url.Parse(srv.URL)
	t.Setenv("SONARLESS_SERVER_PORT", u.Port())
	cfg, p := scanEnv(t) // detected key "app"
	var prepared string
	var recorded []idle.Proc
	fakePrepare(t, func(_ context.Context, cfg *config.Config, _ *sonar.Server, p *project.Project) (string, error) {
		prepared = p.Key
		recorded = idle.Running(cfg, idle.KindScan)
		return "tok", nil
	})
	fakeScanner(t)
	for _, define := range []string{"sonar.projectKey=ci-key", "-Dsonar.projectKey=ci-key"} {
		t.Run(define, func(t *testing.T) {
			mu.Lock()
			pending, polled, gated = 3, nil, nil
			mu.Unlock()
			// When it is scanned with -D sonar.projectKey=ci-key
			res, err := RunGate(context.Background(), cfg, &sonar.Server{Cfg: cfg, Log: io.Discard}, p,
				Options{Out: io.Discard, ExtraArgs: []string{define, "sonar.projectName=CI name"}})
			if err != nil {
				t.Fatal(err)
			}
			mu.Lock()
			defer mu.Unlock()
			// Then the scan returns only once ci-key's report is processed,
			// with ci-key's gate, and every step used ci-key
			if pending != 0 {
				t.Errorf("returned with %d polls of ci-key's report still pending (polled %v)", pending, polled)
			}
			if res.Gate != "OK" || len(gated) != 1 || gated[0] != "ci-key" {
				t.Errorf("gate %q read for %v, want OK for ci-key", res.Gate, gated)
			}
			for _, k := range polled {
				if k != "ci-key" {
					t.Errorf("polled the report queue of %q", k)
				}
			}
			if prepared != "ci-key" {
				t.Errorf("prepared project %q, want ci-key", prepared)
			}
			if len(recorded) != 1 || recorded[0].Project != "ci-key" {
				t.Errorf("status listed %+v, want the scan of ci-key", recorded)
			}
			if p.Key != "app" {
				t.Errorf("the caller's project changed to %q", p.Key)
			}
		})
	}
}

func TestScannerCacheIsMounted(t *testing.T) {
	cfg, p := scanEnv(t)
	args, err := cliArgs(cfg, p, "tok", map[string]string{})
	if err != nil {
		t.Fatal(err)
	}
	cache := filepath.Join(cfg.CacheDir, "scanner")
	if fi, err := os.Stat(cache); err != nil || !fi.IsDir() {
		t.Fatalf("cache dir not created: %v", err)
	}
	joined := strings.Join(args, "\n")
	for _, want := range []string{"SONAR_USER_HOME=" + scannerHome, cache + ":" + scannerHome} {
		if !strings.Contains(joined, want) {
			t.Errorf("args lack %q:\n%s", want, joined)
		}
	}
}

// The scanner image's own work dir (/tmp/.scannerwork) is writable only by
// uid 1000, so a scan run as any other host user must get its own.
func TestScannerWorkDirWorksForAnyUID(t *testing.T) {
	if runtime.GOOS != "linux" {
		t.Skip("the container runs as the host user only on Linux")
	}
	cfg, p := scanEnv(t)
	args, err := cliArgs(cfg, p, "tok", map[string]string{})
	if err != nil {
		t.Fatal(err)
	}
	joined := strings.Join(args, "\n")
	if !strings.Contains(joined, "-e\nSCANNER_WORKDIR_PATH="+scannerWorkDir+"\n") {
		t.Errorf("args do not override the image's work dir:\n%s", joined)
	}
}
