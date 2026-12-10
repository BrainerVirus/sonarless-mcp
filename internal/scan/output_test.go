package scan

import (
	"context"
	"io"
	"os"
	"runtime"
	"strings"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// noisyScanner is a scanner that prints 100 numbered lines, then exits
// with status.
func noisyScanner(status string) string {
	return "echo \"$@\" > \"$ARGS\"\ni=1\nwhile [ $i -le 100 ]; do echo \"INFO: analyzer line $i\"; i=$((i+1)); done\n" +
		"echo 'ERROR: last words of the scanner'\nexit " + status + "\n"
}

// scanWith runs a scan of a CLI project against the fake server and
// scanner, returning its output, config and error.
func scanWith(t *testing.T, opt Options) (string, *config.Config, error) {
	t.Helper()
	cfg, p := scanEnv(t)
	return scanProject(t, cfg, p, opt)
}

func scanProject(t *testing.T, cfg *config.Config, p *project.Project, opt Options) (string, *config.Config, error) {
	t.Helper()
	fakePrepare(t, func(context.Context, *config.Config, *sonar.Server, *project.Project) (string, error) {
		return "tok", nil
	})
	var out strings.Builder
	opt.Out = &out
	_, err := RunGate(context.Background(), cfg, &sonar.Server{Cfg: cfg, Log: io.Discard}, p, opt)
	return out.String(), cfg, err
}

func skipOnWindows(t *testing.T) {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("shell-script fake docker")
	}
}

func TestScanByDefaultPrintsASummaryAndSavesTheFullLog(t *testing.T) {
	skipOnWindows(t)
	fakeSonar(t, "OK")
	fakeDocker(t, noisyScanner("0"))
	out, cfg, err := scanWith(t, Options{})
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(out, "analyzer line") {
		t.Errorf("the scanner's output reached the summary:\n%s", out)
	}
	logPath := LogPath(cfg, "app")
	for _, want := range []string{"Quality gate: OK", "Scanner finished in ", "log:     " + logPath,
		"metrics:   new issues 3, bugs 2, coverage 81.5%", "search_sonar_issues", "dashboard?id=app"} {
		if !strings.Contains(out, want) {
			t.Errorf("summary lacks %q:\n%s", want, out)
		}
	}
	b, err := os.ReadFile(logPath)
	if err != nil {
		t.Fatalf("no scan log: %v", err)
	}
	if !strings.Contains(string(b), "INFO: analyzer line 1\n") || !strings.Contains(string(b), "analyzer line 100") {
		t.Errorf("the log lacks the scanner's output:\n%s", b)
	}
	if fi, _ := os.Stat(logPath); fi.Mode().Perm() != 0o600 {
		t.Errorf("log mode %v, want 0600", fi.Mode().Perm())
	}
}

func TestScanVerboseStreamsTheScannerOutputAndStillSavesIt(t *testing.T) {
	skipOnWindows(t)
	fakeSonar(t, "OK")
	fakeDocker(t, noisyScanner("0"))
	out, cfg, err := scanWith(t, Options{Verbose: true})
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(out, "INFO: analyzer line 1\n") || !strings.Contains(out, "analyzer line 100") {
		t.Errorf("--verbose did not stream the scanner's output:\n%s", out)
	}
	if b, _ := os.ReadFile(LogPath(cfg, "app")); !strings.Contains(string(b), "analyzer line 100") {
		t.Errorf("--verbose did not save the log:\n%s", b)
	}
}

func TestAFailedScanShowsTheTailOfItsLog(t *testing.T) {
	skipOnWindows(t)
	fakeDocker(t, noisyScanner("3"))
	out, cfg, err := scanWith(t, Options{})
	if err == nil {
		t.Fatal("a failing scanner did not fail the scan")
	}
	if !strings.Contains(err.Error(), "cli scan failed") || !strings.Contains(err.Error(), "full log: "+LogPath(cfg, "app")) {
		t.Errorf("error %q does not name the scan and its log", err)
	}
	if !strings.Contains(out, "ERROR: last words of the scanner") || !strings.Contains(out, "analyzer line 100") {
		t.Errorf("the failure does not show the end of the log:\n%s", out)
	}
	if strings.Contains(out, "analyzer line 1\n") || strings.Contains(out, "analyzer line 50\n") {
		t.Errorf("the failure shows more than the tail of the log:\n%s", out)
	}
}

func TestScanOutsideAGitRepositoryTurnsSCMOff(t *testing.T) {
	skipOnWindows(t)
	fakeSonar(t, "OK")
	args := fakeDocker(t, noisyScanner("0"))
	cfg, p := scanEnv(t)
	if _, _, inRepo := findDotGit(p.Root); inRepo {
		t.Skip("the temp dir is inside a git repository")
	}
	out, _, err := scanProject(t, cfg, p, Options{})
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(out, "scm:     off (not a git repository); -D sonar.scm.disabled=false keeps it on\n") {
		t.Errorf("output does not say SCM is off:\n%s", out)
	}
	if b, _ := os.ReadFile(args); !strings.Contains(string(b), "-Dsonar.scm.disabled=true") {
		t.Errorf("scanner args lack -Dsonar.scm.disabled=true: %s", b)
	}
}

func TestAnExplicitSCMSettingWins(t *testing.T) {
	skipOnWindows(t)
	for _, v := range []string{"false", "true"} {
		t.Run(v, func(t *testing.T) {
			fakeSonar(t, "OK")
			args := fakeDocker(t, noisyScanner("0"))
			out, _, err := scanWith(t, Options{ExtraArgs: []string{"sonar.scm.disabled=" + v}})
			if err != nil {
				t.Fatal(err)
			}
			if strings.Contains(out, "scm:") {
				t.Errorf("an explicit setting was second-guessed:\n%s", out)
			}
			b, _ := os.ReadFile(args)
			if !strings.Contains(string(b), "-Dsonar.scm.disabled="+v) || strings.Count(string(b), "sonar.scm.disabled") != 1 {
				t.Errorf("scanner args do not carry the user's value only: %s", b)
			}
		})
	}
}

func TestASCMSettingInTheProjectWins(t *testing.T) {
	skipOnWindows(t)
	fakeSonar(t, "OK")
	args := fakeDocker(t, noisyScanner("0"))
	cfg, p := scanEnv(t)
	p.Props = map[string]string{"sonar.scm.disabled": "false"} // as read from sonar-project.properties
	out, _, err := scanProject(t, cfg, p, Options{})
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(out, "scm:") {
		t.Errorf("the project's setting was second-guessed:\n%s", out)
	}
	if b, _ := os.ReadFile(args); strings.Contains(string(b), "sonar.scm.disabled") {
		t.Errorf("scan overrode the project's setting: %s", b)
	}
}
