package cli

import (
	"bytes"
	"context"
	"encoding/json"
	"io/fs"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/clients"
	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/idle"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/update"
)

// dockerFake is what the fake `docker` on PATH answers.
type dockerFake struct {
	versionErr string            // the daemon's error; "" answers version 27.0
	status     map[string]string // container name -> state; others don't exist
	stats      map[string]string // container name -> "<MemUsage>\t<MemPerc>"
}

func installFakeDocker(t *testing.T, f dockerFake) {
	t.Helper()
	var s strings.Builder
	s.WriteString("#!/bin/sh\ncase \"$1 $2\" in\n")
	if f.versionErr != "" {
		s.WriteString("  version*) echo '" + f.versionErr + "' >&2; exit 1 ;;\n")
	} else {
		s.WriteString("  version*) echo 27.0 ;;\n")
	}
	s.WriteString("  'container inspect')\n    case \"$3\" in\n")
	for name, st := range f.status {
		s.WriteString("      " + name + `) echo '[{"Name":"/` + name + `","Image":"sha256:1","Config":{"Image":"img:` + name + `"},"State":{"Status":"` + st + `"}}]' ;;` + "\n")
	}
	s.WriteString("      *) echo \"Error: No such container: $3\" >&2; exit 1 ;;\n    esac ;;\n")
	s.WriteString("  stats*)\n    for n in \"$@\"; do case \"$n\" in\n")
	for name, line := range f.stats {
		usage, perc, _ := strings.Cut(line, "\t")
		s.WriteString("      " + name + ") printf '%s\\t%s\\t%s\\n' \"$n\" '" + usage + "' '" + perc + "' ;;\n")
	}
	s.WriteString("    esac; done ;;\n  'ps -a') ;;\n  'image inspect') exit 1 ;;\nesac\n")
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "docker"), []byte(s.String()), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", dir+string(os.PathListSeparator)+os.Getenv("PATH"))
}

// freePort is a localhost port nothing listens on.
func freePort(t *testing.T) int {
	t.Helper()
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	return l.Addr().(*net.TCPAddr).Port
}

// doctorFixture is an isolated install: its own home, instance and ports,
// one sonarless-mcp binary on its PATH, no clients, nothing listening and
// the fake docker f.
func doctorFixture(t *testing.T, f dockerFake) *doctorEnv {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("shell-script fake docker")
	}
	home := t.TempDir()
	t.Setenv("SONARLESS_HOME", home)
	t.Setenv("XDG_CONFIG_HOME", filepath.Join(home, "xdg"))
	t.Setenv("XDG_CACHE_HOME", "")
	t.Setenv("CODEX_HOME", "")
	t.Setenv("COPILOT_HOME", "")
	t.Setenv("SONARLESS_INSTANCE", "doctest")
	t.Setenv("SONARLESS_AUTO_UPDATE", "")
	t.Setenv("SONARLESS_MCP_ENGINE", "java") // the container checks; native has its own test
	for _, k := range []string{"SONARLESS_SERVER_PORT", "SONARLESS_MCP_PORT", "SONARLESS_GATEWAY_PORT"} {
		t.Setenv(k, strconv.Itoa(freePort(t)))
	}
	installFakeDocker(t, f)
	e, err := load("", false)
	if err != nil {
		t.Fatal(err)
	}
	bin := t.TempDir()
	exe := filepath.Join(bin, "sonarless-mcp")
	if err := os.WriteFile(exe, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	exe, _ = filepath.EvalSymlinks(exe)
	notFound := func(string) (string, error) { return "", os.ErrNotExist }
	return &doctorEnv{
		e: e, exe: exe, path: bin, now: time.Now(),
		ce:        clients.Env{Home: t.TempDir(), GOOS: runtime.GOOS, Look: notFound, Run: func(string, ...string) (string, error) { return "", os.ErrNotExist }},
		listening: func(int) bool { return false },
	}
}

// asRelease runs the test as sonarless-mcp v.
func asRelease(t *testing.T, v string) {
	t.Helper()
	old := version
	version = v
	t.Cleanup(func() { version = old })
}

func findCheck(t *testing.T, r doctorReport, id string) doctorCheck {
	t.Helper()
	for _, c := range r.Checks {
		if c.ID == id {
			return c
		}
	}
	t.Fatalf("no check %q in %+v", id, r.Checks)
	return doctorCheck{}
}

func wantCheck(t *testing.T, c doctorCheck, status, summary, fix string) {
	t.Helper()
	if c.Status != status || !strings.Contains(c.Summary, summary) || !strings.Contains(c.Fix, fix) {
		t.Errorf("%s = %s %q (fix %q); want %s with %q (fix %q)", c.ID, c.Status, c.Summary, c.Fix, status, summary, fix)
	}
}

func doctorRun(t *testing.T, d *doctorEnv, in string, o doctorOptions) (out, errOut string, err error) {
	t.Helper()
	var ob, eb bytes.Buffer
	err = runDoctor(context.Background(), strings.NewReader(in), &ob, &eb, d, o)
	return ob.String(), eb.String(), err
}

func TestGivenNoDockerCLIWhenDoctorRunsThenDockerFailsAndItExitsOne(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	t.Setenv("PATH", t.TempDir())
	out, _, err := doctorRun(t, d, "", doctorOptions{})
	if exitCode(err) != 1 {
		t.Fatalf("exit %d (%v), want 1", exitCode(err), err)
	}
	if !strings.Contains(out, "FAIL  docker") || !strings.Contains(out, "fix: install Docker") {
		t.Errorf("output:\n%s", out)
	}
	if strings.Contains(out, "container.server") {
		t.Errorf("container checks ran without docker:\n%s", out)
	}
}

func TestGivenDockerPermissionDeniedWhenDoctorRunsThenTheFixAddsTheUserToTheDockerGroup(t *testing.T) {
	d := doctorFixture(t, dockerFake{versionErr: "permission denied while trying to connect to the Docker daemon socket"})
	d.ce.GOOS = "linux"
	r := collectDoctor(context.Background(), d)
	wantCheck(t, findCheck(t, r, "docker"), checkFail, "permission denied", `sudo usermod -aG docker "$USER"`)
	if r.Overall != checkFail {
		t.Errorf("overall %s, want fail", r.Overall)
	}
}

func TestGivenDockerDownWhenDoctorRunsThenItSaysHowToStartIt(t *testing.T) {
	d := doctorFixture(t, dockerFake{versionErr: "Cannot connect to the Docker daemon"})
	d.ce.GOOS = "darwin"
	wantCheck(t, findCheck(t, collectDoctor(context.Background(), d), "docker"), checkFail, "not reachable", "start Docker Desktop")
}

func TestGivenRunningContainersWhenDoctorRunsThenMemoryNearTheLimitWarns(t *testing.T) {
	d := doctorFixture(t, dockerFake{
		status: map[string]string{"doctest-server": "running", "doctest-mcp": "running"},
		stats:  map[string]string{"doctest-server": "500MiB / 2GiB\t24.41%", "doctest-mcp": "190MiB / 200MiB\t95.00%"},
	})
	r := collectDoctor(context.Background(), d)
	wantCheck(t, findCheck(t, r, "docker"), checkPass, "27.0", "")
	wantCheck(t, findCheck(t, r, "container.server"), checkPass, "memory 500MiB of 2GiB (24%)", "")
	wantCheck(t, findCheck(t, r, "container.mcp"), checkWarn, "near its limit", "give Docker more memory")
}

func TestGivenStoppedOrMissingContainersWhenDoctorRunsThenTheyPass(t *testing.T) {
	d := doctorFixture(t, dockerFake{status: map[string]string{"doctest-server": "exited"}})
	r := collectDoctor(context.Background(), d)
	wantCheck(t, findCheck(t, r, "container.server"), checkPass, "starts on next use", "")
	wantCheck(t, findCheck(t, r, "container.mcp"), checkPass, "not created yet", "")
}

func TestGivenADeadServerContainerWhenDoctorRunsThenItFailsWithAStartRepair(t *testing.T) {
	d := doctorFixture(t, dockerFake{status: map[string]string{"doctest-server": "dead"}})
	c := findCheck(t, collectDoctor(context.Background(), d), "container.server")
	wantCheck(t, c, checkFail, "is dead", "sonarless-mcp stop, then sonarless-mcp start")
	if c.repair == nil || c.repair.What != "start the SonarQube server" {
		t.Errorf("repair = %+v", c.repair)
	}
}

// symlinkedTempDir is a temp directory reached through a symlink, and its
// real path with every symlink resolved (the temp dir itself may be one).
func symlinkedTempDir(t *testing.T) (link, real string) {
	t.Helper()
	real, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	link = filepath.Join(t.TempDir(), "link")
	if err := os.Symlink(real, link); err != nil {
		t.Skip("no symlinks here:", err)
	}
	return link, real
}

func TestGivenSeveralCopiesOnPathWhenDoctorRunsThenBinaryWarns(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	wantCheck(t, checkBinary(d), checkPass, "the only copy on PATH", "")

	// PATH names the other copy through a symlinked directory, as macOS's
	// /var/folders is /private/var/folders: doctor reports the real path.
	other, real := symlinkedTempDir(t)
	if err := os.WriteFile(filepath.Join(other, "sonarless-mcp"), []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	ours := d.path
	d.path = ours + string(os.PathListSeparator) + other
	wantCheck(t, checkBinary(d), checkWarn, "2 installs on PATH", "delete the other copies: "+filepath.Join(real, "sonarless-mcp"))
	d.path = other + string(os.PathListSeparator) + ours
	wantCheck(t, checkBinary(d), checkWarn, "but PATH runs "+filepath.Join(real, "sonarless-mcp"), "keep one install")
	d.path = t.TempDir()
	wantCheck(t, checkBinary(d), checkWarn, "no sonarless-mcp on PATH", "add "+filepath.Dir(d.exe)+" to PATH")
}

func TestGivenANewerCachedReleaseWhenDoctorRunsThenVersionWarnsWithTheUpgradeCommand(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	asRelease(t, "2.0.0")
	path := update.StatePath(d.e.cfg.CacheDir)
	if err := update.WriteState(path, update.State{CheckedAt: time.Now(), LatestVersion: "2.1.0"}); err != nil {
		t.Fatal(err)
	}
	checks := checkVersion(context.Background(), d)
	wantCheck(t, checks[0], checkWarn, "2.1.0 is out", "sonarless-mcp upgrade")
	wantCheck(t, checks[1], checkPass, "on (log "+filepath.Join(d.e.cfg.CacheDir, "update.log"), "")

	_ = update.WriteState(path, update.State{CheckedAt: time.Now(), LatestVersion: "2.0.0"})
	wantCheck(t, checkVersion(context.Background(), d)[0], checkPass, "2.0.0 is the latest release", "")
}

func TestGivenCheckLatestWhenDoctorRunsThenItAsksAndCachesTheRelease(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	asRelease(t, "2.0.0")
	asked := 0
	d.latest = func(context.Context) (*update.Release, error) {
		asked++
		return &update.Release{Tag: "v2.2.0", PublishedAt: time.Now()}, nil
	}
	wantCheck(t, checkVersion(context.Background(), d)[0], checkWarn, "2.2.0 is out", "sonarless-mcp upgrade")
	if asked != 1 || update.ReadState(update.StatePath(d.e.cfg.CacheDir)).LatestVersion != "2.2.0" {
		t.Errorf("asked %d times; cached %q", asked, update.ReadState(update.StatePath(d.e.cfg.CacheDir)).LatestVersion)
	}
}

func TestGivenAFailedBackgroundUpgradeWhenDoctorRunsThenItNamesTheErrorAndTheLog(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	asRelease(t, "2.0.0")
	st := update.State{CheckedAt: time.Now(), LatestVersion: "2.1.0",
		Auto: update.AutoState{FailedVersion: "2.1.0", FailedAt: time.Now(), Error: "signature check failed", Failures: 2}}
	if err := update.WriteState(update.StatePath(d.e.cfg.CacheDir), st); err != nil {
		t.Fatal(err)
	}
	c := checkVersion(context.Background(), d)[1]
	wantCheck(t, c, checkWarn, "signature check failed", "sonarless-mcp upgrade")
	if !strings.Contains(c.Summary, filepath.Join(d.e.cfg.CacheDir, "update.log")) || !strings.Contains(c.Summary, "2 time(s)") {
		t.Errorf("summary %q", c.Summary)
	}
}

func TestGivenAPortTakenByAnotherProgramWhenDoctorRunsThenItFailsWithTheConfigSetFix(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	d.listening = func(p int) bool { return p == d.e.cfg.Int(config.ServerPort) }
	r := collectDoctor(context.Background(), d)
	wantCheck(t, findCheck(t, r, "port.server"), checkFail, "taken by another program", "sonarless-mcp config set SONARLESS_SERVER_PORT <free port>")
	wantCheck(t, findCheck(t, r, "port.gateway"), checkPass, "free for the gateway", "")
}

func TestGivenTheServerContainerRunningWhenItsPortListensThenThePortPasses(t *testing.T) {
	d := doctorFixture(t, dockerFake{status: map[string]string{"doctest-server": "running"}})
	d.listening = func(int) bool { return true }
	r := collectDoctor(context.Background(), d)
	wantCheck(t, findCheck(t, r, "port.server"), checkPass, "used by the SonarQube server", "")
	wantCheck(t, findCheck(t, r, "port.mcp"), checkFail, "taken by another program", "SONARLESS_MCP_PORT")
}

// fakeClient is a client whose entry lives in memory.
func fakeClient(id string, detected bool, entry *string, direct clients.Needs, registered *int) clients.Client {
	return clients.Client{
		ID: id, Label: "Fake " + id, Direct: direct,
		Detected: func(clients.Env) bool { return detected },
		Entry:    func(clients.Env) (string, bool) { return *entry, *entry != "" },
		Register: func(_ clients.Env, exe string) (string, error) {
			*registered++
			*entry = `{"command": "` + exe + `", "args": ["mcp"]}`
			return clients.ServerName, nil
		},
		Where: func(clients.Env) string { return "fake.json" },
	}
}

func TestGivenADirectClientAndNoGatewayWhenDoctorRunsThenGatewayAndAutostartWarnWithRepairs(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	entry := `{"url": "` + d.e.cfg.GatewayURL() + `"}`
	n := 0
	d.clients = []clients.Client{fakeClient("opencode", true, &entry, clients.DirectAutostart, &n)}
	d.ce.GOOS = "linux"
	d.ce.Look = func(name string) (string, error) {
		if name == "systemctl" {
			return "/bin/systemctl", nil
		}
		return "", os.ErrNotExist
	}
	checks := checkGateway(context.Background(), d)
	wantCheck(t, checks[0], checkWarn, "not running; Fake opencode connects to it", "sonarless-mcp ensure")
	wantCheck(t, checks[1], checkWarn, "Fake opencode needs the gateway running at login", "sonarless-mcp setup")
	if checks[0].repair == nil || checks[1].repair == nil {
		t.Error("gateway and autostart should be repairable")
	}
	wantCheck(t, findCheck(t, collectDoctor(context.Background(), d), "client.opencode"), checkPass, "direct HTTP to the gateway", "")

	d.clients = append(d.clients, fakeClient("cursor", true, &entry, clients.DirectAutostartEnv, &n))
	checks = checkGateway(context.Background(), d)
	wantCheck(t, checks[0], checkWarn, "not running; Fake opencode, Fake cursor connect to it", "sonarless-mcp ensure")
	wantCheck(t, checks[1], checkWarn, "Fake opencode, Fake cursor need the gateway running at login", "sonarless-mcp setup")
}

func TestGivenOnlyStdioClientsWhenTheGatewayIsDownThenItPasses(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	entry := `{"command": "` + d.exe + `"}`
	n := 0
	d.clients = []clients.Client{fakeClient("cursor", true, &entry, clients.DirectAutostartEnv, &n)}
	checks := checkGateway(context.Background(), d)
	wantCheck(t, checks[0], checkPass, "no client connects to it directly", "")
	wantCheck(t, checks[1], checkPass, "no login service", "")
}

func TestGivenABridgeStartedBeforeTheBinaryChangedWhenDoctorRunsThenItAsksToRestartClients(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	fakeProcs(t, map[int]string{5100: d.exe + " mcp /ws/a", 5101: d.exe + " mcp /ws/b"})
	for _, p := range []idle.Proc{
		{Kind: idle.KindShim, PID: 5100, Exe: d.exe, Verb: "mcp", Started: time.Now().Add(-time.Hour)},
		{Kind: idle.KindShim, PID: 5101, Exe: d.exe, Verb: "mcp", Started: time.Now().Add(time.Hour)},
	} {
		if _, err := idle.Register(d.e.cfg, p); err != nil {
			t.Fatal(err)
		}
	}
	wantCheck(t, checkBridges(d), checkWarn, "1 of 2 stdio bridge(s) run an older sonarless-mcp binary (pid 5100)", "restart the AI clients")
}

func TestGivenNoBridgesWhenDoctorRunsThenBridgesPass(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	wantCheck(t, checkBridges(d), checkPass, "no stdio bridges running", "")
}

// fakeSonar answers /api/authentication/validate with valid.
func fakeSonar(t *testing.T, valid bool) *httptest.Server {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/authentication/validate" {
			http.NotFound(w, r)
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]bool{"valid": valid})
	}))
	t.Cleanup(srv.Close)
	return srv
}

func TestGivenTheRunningServerWhenItAcceptsOrRejectsTheTokenThenTokenPassesOrWarns(t *testing.T) {
	for _, valid := range []bool{true, false} {
		t.Run(strconv.FormatBool(valid), func(t *testing.T) {
			srv := fakeSonar(t, valid)
			d := doctorFixture(t, dockerFake{status: map[string]string{"doctest-server": "running"}})
			_, port, _ := net.SplitHostPort(strings.TrimPrefix(srv.URL, "http://"))
			t.Setenv("SONARLESS_SERVER_PORT", port)
			e, err := load("", false)
			if err != nil {
				t.Fatal(err)
			}
			d.e = e
			if err := os.MkdirAll(e.cfg.ConfigDir, 0o700); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(filepath.Join(e.cfg.ConfigDir, "token"), []byte("squ_abc"), 0o600); err != nil {
				t.Fatal(err)
			}
			c := checkToken(context.Background(), d, true)
			if valid {
				wantCheck(t, c, checkPass, "accepts the stored token", "")
			} else {
				wantCheck(t, c, checkWarn, "rejects the stored token", "sonarless-mcp doctor --fix")
				if c.repair == nil {
					t.Error("a rejected token should be repairable")
				}
			}
		})
	}
}

func TestGivenRemotesWhenDoctorRunsThenOfflineWarnsAndARejectedTokenFails(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	good, bad := fakeSonar(t, true), fakeSonar(t, false)
	for name, u := range map[string]string{"ci": good.URL, "old": bad.URL, "vpn": "http://127.0.0.1:" + strconv.Itoa(freePort(t))} {
		if _, err := remote.Add(d.e.cfg, remote.Remote{Name: name, URL: u}, "squ_tok"); err != nil {
			t.Fatal(err)
		}
	}
	r := collectDoctor(context.Background(), d)
	wantCheck(t, findCheck(t, r, "remote.ci"), checkPass, "token accepted", "")
	wantCheck(t, findCheck(t, r, "remote.old"), checkFail, "rejects the stored token", "sonarless-mcp remote update old --token")
	wantCheck(t, findCheck(t, r, "remote.vpn"), checkWarn, "unreachable right now", "connect to the VPN")
}

func TestGivenNoRemotesWhenDoctorRunsThenRemotesPass(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	wantCheck(t, checkRemotes(context.Background(), d)[0], checkPass, "none configured", "")
}

func TestGivenTheNativeEngineWhenDoctorRunsThenEngineSaysSoAndNoMCPPortIsChecked(t *testing.T) {
	t.Setenv("SONARLESS_MCP_ENGINE", "native")
	d := doctorFixture(t, dockerFake{})
	t.Setenv("SONARLESS_MCP_ENGINE", "native")
	e, _ := load("", false)
	d.e = e
	r := collectDoctor(context.Background(), d)
	wantCheck(t, findCheck(t, r, "engine"), checkPass, "native: sonarless-mcp answers", "")
	for _, c := range r.Checks {
		if c.ID == "port.mcp" || c.ID == "container.mcp" {
			t.Errorf("native engine checked %s", c.ID)
		}
	}
}

func TestGivenAStaleSkillCopyWhenDoctorFixesWithYesThenTheCopyIsCurrent(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	asRelease(t, "2.0.0")
	dir := filepath.Join(d.ce.Home, ".claude", "skills")
	if _, err := clients.InstallSkillDir(dir, "1.0.0"); err != nil {
		t.Fatal(err)
	}
	clients.RecordSkills(d.ce, []string{dir}, "1.0.0")
	c := checkSkill(d)
	wantCheck(t, c, checkWarn, "1 stale cop(ies)", "sonarless-mcp skill sync")

	if _, _, err := doctorRun(t, d, "", doctorOptions{Fix: true, Yes: true}); err != nil {
		t.Fatal(err)
	}
	if got := clients.InspectSkill(d.ce, dir, "2.0.0").State; got != clients.StateCurrent {
		t.Errorf("copy is %s after --fix", got)
	}
	wantCheck(t, checkSkill(d), checkPass, "every copy is at 2.0.0", "")
}

func TestGivenADetectedClientWithoutTheSkillWhenDoctorRunsThenSkillInstallIsTheFix(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	asRelease(t, "2.0.0")
	entry, n := "", 0
	d.clients = []clients.Client{fakeClient("claude", true, &entry, clients.ShimOnly, &n)}
	wantCheck(t, checkSkill(d), checkWarn, "no copy in "+filepath.Join(d.ce.Home, ".claude", "skills"), "sonarless-mcp skill install")
}

func TestGivenClientEntriesWhenDoctorRunsThenEachIsCheckedAgainstThisBinary(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	unregistered, old, current, absent := "", `{"command": "/old/bin/sonarless-mcp", "args": ["mcp"]}`, `{"command": "`+d.exe+`"}`, ""
	n := 0
	d.clients = []clients.Client{
		fakeClient("claude", true, &unregistered, clients.ShimOnly, &n),
		fakeClient("cursor", true, &old, clients.ShimOnly, &n),
		fakeClient("codex", false, &current, clients.ShimOnly, &n),
		fakeClient("vscode", false, &absent, clients.ShimOnly, &n),
	}
	checks := checkClients(d)
	if len(checks) != 3 {
		t.Fatalf("checks %+v: a client neither installed nor registered should be left out", checks)
	}
	wantCheck(t, checks[0], checkWarn, "installed but sonarless-mcp is not registered", "sonarless-mcp setup --clients claude")
	wantCheck(t, checks[1], checkWarn, "entry runs /old/bin/sonarless-mcp, not "+d.exe, "sonarless-mcp setup --clients cursor --stdio")
	wantCheck(t, checks[2], checkPass, "registered (stdio bridge) in fake.json", "")
}

func TestGivenAFixableClientWhenFixIsNotConfirmedThenNothingIsRepaired(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	entry, n := "", 0
	d.clients = []clients.Client{fakeClient("claude", true, &entry, clients.ShimOnly, &n)}

	old := stdinIsTTY
	t.Cleanup(func() { stdinIsTTY = old })
	stdinIsTTY = func() bool { return false }
	if _, _, err := doctorRun(t, d, "y\n", doctorOptions{Fix: true}); err == nil || !strings.Contains(err.Error(), "--yes") {
		t.Errorf("non-TTY --fix without --yes: err %v", err)
	}
	stdinIsTTY = func() bool { return true }
	out, _, _ := doctorRun(t, d, "n\n", doctorOptions{Fix: true})
	if !strings.Contains(out, "register sonarless-mcp in Fake claude (client.claude)") || !strings.Contains(out, "Apply these repairs? [y/N]") ||
		!strings.Contains(out, "Nothing changed.") {
		t.Errorf("output:\n%s", out)
	}
	if n != 0 {
		t.Fatalf("registered %d times without a yes", n)
	}
	out, _, _ = doctorRun(t, d, "y\n", doctorOptions{Fix: true})
	if n != 1 || !strings.Contains(out, "✓ register sonarless-mcp in Fake claude") {
		t.Fatalf("registered %d times; output:\n%s", n, out)
	}
	if !strings.Contains(out, "PASS  client.claude") {
		t.Errorf("the report after --fix should show the repaired client:\n%s", out)
	}
}

func TestGivenAClientOnAnOldBinaryWhenDoctorFixesItThenItKeepsItsTransport(t *testing.T) {
	for _, tc := range []struct {
		name, entry string // %s: the gateway URL
		want        string // "stdio" or "direct"
	}{
		{"stdio bridge", `{"command": "/old/bin/sonarless-mcp", "args": ["mcp"]}`, "stdio"},
		{"direct HTTP", `{"type": "http", "url": "%s", "headersHelper": "/old/bin/sonarless-mcp ensure --headers"}`, "direct"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			d := doctorFixture(t, dockerFake{})
			entry := strings.ReplaceAll(tc.entry, "%s", d.e.cfg.GatewayURL())
			var got []string
			d.clients = []clients.Client{{
				ID: "claude", Label: "Fake claude", Direct: clients.DirectHook,
				Detected: func(clients.Env) bool { return true },
				Entry:    func(clients.Env) (string, bool) { return entry, true },
				Register: func(_ clients.Env, exe string) (string, error) {
					got = append(got, "stdio")
					entry = `{"command": "` + exe + `", "args": ["mcp"]}`
					return clients.ServerName, nil
				},
				RegisterDirect: func(_ clients.Env, dr clients.Direct) (string, error) {
					got = append(got, "direct")
					entry = `{"type": "http", "url": "` + dr.URL + `", "headersHelper": "` + dr.HeadersHelper() + `"}`
					return clients.ServerName, nil
				},
				Where: func(clients.Env) string { return "fake.json" },
			}}
			out, _, _ := doctorRun(t, d, "", doctorOptions{Fix: true, Yes: true})
			if !slices.Equal(got, []string{tc.want}) {
				t.Errorf("registered %v, want [%s]; output:\n%s", got, tc.want, out)
			}
		})
	}
}

func TestGivenOnlyUnrepairableProblemsWhenFixRunsThenItAsksNothing(t *testing.T) {
	d := doctorFixture(t, dockerFake{versionErr: "Cannot connect"})
	old := stdinIsTTY
	t.Cleanup(func() { stdinIsTTY = old })
	stdinIsTTY = func() bool { return false }
	out, _, err := doctorRun(t, d, "", doctorOptions{Fix: true})
	if !strings.Contains(out, "Nothing --fix can repair") || exitCode(err) != 1 {
		t.Errorf("exit %d; output:\n%s", exitCode(err), out)
	}
}

func TestGivenJSONWhenDoctorRunsThenTheSchemaIsStable(t *testing.T) {
	d := doctorFixture(t, dockerFake{status: map[string]string{"doctest-server": "dead"}})
	out, _, err := doctorRun(t, d, "", doctorOptions{JSON: true})
	if exitCode(err) != 1 {
		t.Errorf("exit %d, want 1 (a failing check)", exitCode(err))
	}
	var raw map[string]json.RawMessage
	if err := json.Unmarshal([]byte(out), &raw); err != nil {
		t.Fatalf("%v:\n%s", err, out)
	}
	var keys []string
	for k := range raw {
		keys = append(keys, k)
	}
	slices.Sort(keys)
	if want := []string{"arch", "checks", "os", "overall", "schema", "version"}; !slices.Equal(keys, want) {
		t.Errorf("keys %v, want %v", keys, want)
	}
	var r struct {
		Schema  int
		Overall string
		Checks  []map[string]string
	}
	_ = json.Unmarshal([]byte(out), &r)
	if r.Schema != 1 || r.Overall != checkFail || len(r.Checks) == 0 {
		t.Errorf("schema %d overall %s checks %d", r.Schema, r.Overall, len(r.Checks))
	}
	for _, c := range r.Checks {
		for k := range c {
			if !slices.Contains([]string{"id", "status", "summary", "fix"}, k) {
				t.Errorf("check %s has field %q", c["id"], k)
			}
		}
		if c["id"] == "" || c["summary"] == "" || !slices.Contains([]string{checkPass, checkWarn, checkFail}, c["status"]) {
			t.Errorf("check %v", c)
		}
		if c["status"] != checkPass && c["fix"] == "" && c["id"] != "binary" {
			t.Errorf("%s is %s without a fix", c["id"], c["status"])
		}
	}
}

func TestGivenOnlyWarningsWhenDoctorRunsThenItExitsZero(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	d.path = t.TempDir() // binary not on PATH: a warning
	out, _, err := doctorRun(t, d, "", doctorOptions{})
	if err != nil || !strings.Contains(out, "WARN  binary") {
		t.Errorf("err %v; output:\n%s", err, out)
	}
}

func TestGivenTheHomeDirectoryAsTheProjectWhenDoctorRunsThenProjectWarns(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	d.project = &project.Project{Root: d.ce.Home, Key: "home", KeySource: "directory name", Build: "cli"}
	wantCheck(t, checkProject(d), checkWarn, "your home directory", "cd into the project")
	d.project = &project.Project{Root: "/ws/app", Key: "app", KeySource: "sonar-project.properties", Build: "cli"}
	wantCheck(t, checkProject(d), checkPass, "key app (from sonar-project.properties)", "")
}

func TestEntryBinaries(t *testing.T) {
	for _, tc := range []struct{ entry, want string }{
		{`{"command": "/home/u/.local/bin/sonarless-mcp", "args": ["mcp"]}`, "/home/u/.local/bin/sonarless-mcp"},
		{`{"command": ["/opt/x/sonarless-mcp", "mcp"]}`, "/opt/x/sonarless-mcp"},
		{`{"command": "C:\\Users\\u\\bin\\sonarless-mcp.exe"}`, `C:\Users\u\bin\sonarless-mcp.exe`},
		{"sonarqube:\n  Type: http\n  Headers helper: /usr/local/bin/sonarless-mcp ensure --headers\n", "/usr/local/bin/sonarless-mcp"},
		{"[mcp_servers.sonarqube]\ncommand = \"/a b/sonarless-mcp\"\n", "/a b/sonarless-mcp"},
		{`{"type": "http", "url": "http://127.0.0.1:9233/sonarless-mcp"}`, ""},
		{`{"headers": {"Authorization": "Bearer {file:/home/u/.config/sonarless-mcp/mcp-gateway-token}"}}`, ""},
	} {
		got := strings.Join(entryBinaries(tc.entry), ",")
		if got != tc.want {
			t.Errorf("entryBinaries(%q) = %q, want %q", tc.entry, got, tc.want)
		}
	}
}

func TestGivenTheDoctorToolWhenAnAgentCallsItThenItReturnsTheJSONAndChangesNothing(t *testing.T) {
	d := doctorFixture(t, dockerFake{})
	entry, n := "", 0
	d.clients = []clients.Client{fakeClient("claude", true, &entry, clients.ShimOnly, &n)}
	old := newDoctorEnv
	t.Cleanup(func() { newDoctorEnv = old })
	newDoctorEnv = func(*env, bool) *doctorEnv { return d }

	var found bool
	for _, tl := range agentTools(d.e) {
		if tl.Name != "sonarless_doctor" {
			continue
		}
		found = true
		before := snapshotDir(t, os.Getenv("SONARLESS_HOME"))
		text, isErr := tl.Run(context.Background(), map[string]any{})
		var r doctorReport
		if isErr || json.Unmarshal([]byte(text), &r) != nil || len(r.Checks) == 0 {
			t.Fatalf("tool answered (error %v):\n%s", isErr, text)
		}
		if after := snapshotDir(t, os.Getenv("SONARLESS_HOME")); !slices.Equal(before, after) {
			t.Errorf("the tool changed files:\nbefore %v\nafter  %v", before, after)
		}
		if n != 0 {
			t.Error("the tool registered a client")
		}
	}
	if !found {
		t.Fatal("sonarless_doctor is not registered")
	}
}

// snapshotDir lists every file under dir with its size and mtime.
func snapshotDir(t *testing.T, dir string) []string {
	t.Helper()
	var out []string
	_ = filepath.WalkDir(dir, func(p string, de fs.DirEntry, err error) error {
		if err != nil || de.IsDir() {
			return nil
		}
		fi, _ := de.Info()
		out = append(out, p+" "+strconv.FormatInt(fi.Size(), 10)+" "+fi.ModTime().String())
		return nil
	})
	return out
}

// doctor reports an invalid port as a failing check with its fix, and runs
// no other check: they would probe (and --fix start) the wrong ports.
func TestGivenAnInvalidPortWhenDoctorRunsThenItFailsTheConfigCheckOnly(t *testing.T) {
	home := badPortHome(t)
	t.Setenv("SONARLESS_MCP_PORT", "abc")
	installFakeDocker(t, dockerFake{versionErr: "docker must not be asked"})
	root := newRootCommand(context.Background())
	var out, errOut bytes.Buffer
	root.SetOut(&out)
	root.SetErr(&errOut)
	root.SetArgs([]string{"doctor", "--json", "--fix", "--yes"})
	err := root.ExecuteContext(context.Background())
	if err == nil || exitCode(err) != 1 {
		t.Fatalf("doctor: err %v, want exit 1", err)
	}
	var r doctorReport
	if jerr := json.Unmarshal(out.Bytes(), &r); jerr != nil {
		t.Fatalf("doctor --json: %v\n%s", jerr, out.String())
	}
	if r.Overall != checkFail || len(r.Checks) != 2 {
		t.Fatalf("checks = %+v, want the two config failures only", r.Checks)
	}
	server := findCheck(t, r, "config.SONARLESS_SERVER_PORT")
	if server.Status != checkFail || !strings.Contains(server.Summary, `"99999"`) || !strings.Contains(server.Summary, filepath.Join(home, "config.env")) ||
		server.Fix != "sonarless-mcp config set SONARLESS_SERVER_PORT <port 1-65535>" {
		t.Errorf("server check = %+v", server)
	}
	mcpPort := findCheck(t, r, "config.SONARLESS_MCP_PORT")
	if mcpPort.Status != checkFail || !strings.Contains(mcpPort.Summary, "(from env)") || !strings.Contains(mcpPort.Fix, "environment") {
		t.Errorf("mcp check = %+v", mcpPort)
	}
}
