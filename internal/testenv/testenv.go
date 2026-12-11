// Package testenv keeps `go test` away from the real install. Guard, called
// from each package's TestMain, gives the test binary a throwaway home,
// config dirs and instance, closed ports and no route to the docker daemon,
// and puts a trap first on PATH for every external tool the code can run:
// docker, the AI client CLIs, gh, service managers, URL openers and build
// tools. A trap prints TrapMarker and exits TrapExit, so a test that reaches
// one without installing its own fake fails loudly instead of acting on the
// user's machine. Test fakes put earlier on PATH still win.
package testenv

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"testing"
	"time"
)

// TrapExit is a trap's exit status.
const TrapExit = 97

// TrapMarker starts the line a trap prints to stderr.
const TrapMarker = "TEST TRIED TO RUN"

// ReachMarker starts the error of an HTTP dial to a real install's port.
const ReachMarker = "TEST TRIED TO REACH"

// DefaultPorts are the host ports a real install listens on by default
// (gateway, server, MCP). A test that blanks the port settings falls back to
// them, so http.DefaultTransport refuses them under Guard.
var DefaultPorts = []string{"9233", "9234", "9235"}

// SelfMarker starts the line a test binary prints when it is started again
// (a spawn of os.Executable() that escaped its guard) and exits TrapExit.
const SelfMarker = "TEST BINARY STARTED ITSELF:"

// SelfExecOK, set to 1, lets a test run its own binary on purpose (a fake
// helper dispatched from TestMain).
const SelfExecOK = "SL_TEST_SELF_EXEC_OK"

// trapEnv is set by Guard so the test binary, started under a trap's name,
// knows to act as the trap.
const trapEnv = "SL_TEST_TRAP"

// selfEnv is set by Guard to the test binary's path, so a copy of it started
// again (under its own name) knows to stop before re-running the suite.
const selfEnv = "SL_TEST_SELF"

// Traps are the external commands production code runs (or looks up and
// then runs). Read-only helpers (ps, lsof, git, sh) stay real.
var Traps = []string{
	"docker",
	"claude", "code", "codex", "copilot", "cursor", "grok", "opencode", "gh",
	"systemctl", "launchctl", "reg", "wscript", "schtasks",
	"open", "xdg-open", "rundll32",
	"mvn", "gradle", "dotnet", "sonar-scanner",
}

func init() {
	if os.Getenv(trapEnv) == "" {
		return
	}
	actAsTrap()
	refuseSelf()
}

func actAsTrap() {
	name := strings.TrimSuffix(filepath.Base(os.Args[0]), ".exe")
	for _, t := range Traps {
		if name == t {
			fmt.Fprintf(os.Stderr, "%s %s\n", TrapMarker, strings.Join(append([]string{name}, os.Args[1:]...), " "))
			os.Exit(TrapExit)
		}
	}
}

// refuseSelf ends a test binary its own tests started again: unchecked, a
// detached `<test binary> serve` re-runs the suite, which spawns again.
func refuseSelf() {
	parent := os.Getenv(selfEnv)
	if parent == "" || os.Getenv(SelfExecOK) == "1" {
		return
	}
	self, err := os.Executable()
	if err != nil {
		return
	}
	a, err1 := os.Stat(self)
	b, err2 := os.Stat(parent)
	if err1 != nil || err2 != nil || !os.SameFile(a, b) {
		return
	}
	fmt.Fprintf(os.Stderr, "%s %s\n", SelfMarker, strings.Join(os.Args[1:], " "))
	os.Exit(TrapExit)
}

// Guard isolates the test binary, runs the tests and returns their exit
// status: os.Exit(testenv.Guard(m)). Nothing is restored; the process exits.
func Guard(m *testing.M) int {
	dir, err := os.MkdirTemp("", "sonarless-test-")
	if err != nil {
		panic(err)
	}
	if err := isolate(dir); err != nil {
		panic(err)
	}
	code := m.Run()
	_ = os.RemoveAll(dir)
	return code
}

func isolate(dir string) error {
	keepGoEnv()
	blockRealPorts(realPorts())
	for _, kv := range os.Environ() {
		k, _, _ := strings.Cut(kv, "=")
		// GH_TOKEN and GITHUB_TOKEN: no real GitHub token reaches a test.
		if strings.HasPrefix(k, "SONARLESS_") || strings.HasPrefix(k, "SL_TEST_") || k == "GH_TOKEN" || k == "GITHUB_TOKEN" {
			_ = os.Unsetenv(k)
		}
	}
	home := filepath.Join(dir, "home")
	bin := filepath.Join(dir, "trap")
	for _, d := range []string{home, bin} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			return err
		}
	}
	if err := installTraps(bin); err != nil {
		return err
	}
	self, err := os.Executable()
	if err != nil {
		return err
	}
	set := map[string]string{
		"HOME": home, "USERPROFILE": home,
		"XDG_CONFIG_HOME": filepath.Join(home, ".config"), "XDG_DATA_HOME": filepath.Join(home, ".local", "share"),
		"XDG_STATE_HOME": filepath.Join(home, ".local", "state"), "XDG_CACHE_HOME": filepath.Join(home, ".cache"),
		"XDG_RUNTIME_DIR": filepath.Join(home, "run"),
		"APPDATA":         filepath.Join(home, "AppData", "Roaming"), "LOCALAPPDATA": filepath.Join(home, "AppData", "Local"),
		"CLAUDE_CONFIG_DIR": "", "CODEX_HOME": "", "COPILOT_HOME": "",
		// No daemon behind either, so even a direct socket client fails.
		"DOCKER_HOST":    "unix://" + filepath.ToSlash(filepath.Join(dir, "no-docker.sock")),
		"DOCKER_CONTEXT": "", "DOCKER_CONFIG": filepath.Join(home, ".docker"),
		"SONARLESS_HOME":     filepath.Join(home, ".sonarless"),
		"SONARLESS_INSTANCE": "gotest" + strconv.Itoa(os.Getpid()),
		"PATH":               bin + string(os.PathListSeparator) + os.Getenv("PATH"),
		trapEnv:              "1",
		selfEnv:              self,
	}
	for _, k := range []string{"SONARLESS_SERVER_PORT", "SONARLESS_MCP_PORT", "SONARLESS_GATEWAY_PORT"} {
		p, err := closedPort()
		if err != nil {
			return err
		}
		set[k] = strconv.Itoa(p)
	}
	for k, v := range set {
		var err error
		if v == "" {
			err = os.Unsetenv(k)
		} else {
			err = os.Setenv(k, v)
		}
		if err != nil {
			return err
		}
	}
	return nil
}

// keepGoEnv pins the go command's cache, module and config dirs to the real
// ones before HOME moves, so tests that run `go` neither rebuild from scratch
// nor download modules.
func keepGoEnv() {
	pin := func(k, v string) {
		if os.Getenv(k) == "" && v != "" {
			_ = os.Setenv(k, v)
		}
	}
	if c, err := os.UserCacheDir(); err == nil {
		pin("GOCACHE", filepath.Join(c, "go-build"))
	}
	if c, err := os.UserConfigDir(); err == nil {
		pin("GOENV", filepath.Join(c, "go", "env"))
	}
	if h, err := os.UserHomeDir(); err == nil {
		pin("GOPATH", filepath.Join(h, "go"))
	}
}

// installTraps links this test binary into bin under every trap name. When
// bin is on another volume than the binary, one copy is made and linked.
func installTraps(bin string) error {
	src, err := os.Executable()
	if err != nil {
		return err
	}
	ext := ""
	if runtime.GOOS == "windows" {
		ext = ".exe"
	}
	for _, t := range Traps {
		dst := filepath.Join(bin, t+ext)
		if os.Link(src, dst) == nil {
			continue
		}
		local := filepath.Join(bin, "trap"+ext)
		if src != local {
			if err := copyFile(src, local); err != nil {
				return err
			}
			src = local
			if os.Link(src, dst) == nil {
				continue
			}
		}
		if err := copyFile(src, dst); err != nil {
			return err
		}
	}
	return nil
}

func copyFile(src, dst string) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()
	out, err := os.OpenFile(dst, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o755)
	if err != nil {
		return err
	}
	if _, err := io.Copy(out, in); err != nil {
		out.Close()
		return err
	}
	return out.Close()
}

// closedPort returns a high loopback port nothing listens on: one the OS just
// handed out and took back.
func closedPort() (int, error) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return 0, err
	}
	p := l.Addr().(*net.TCPAddr).Port
	return p, l.Close()
}

// realPorts are the defaults plus the ports the real install was configured
// with, in the environment or its config.env, read before isolating.
func realPorts() map[string]bool {
	ports := map[string]bool{}
	for _, p := range DefaultPorts {
		ports[p] = true
	}
	isPort := func(k string) bool { return strings.HasPrefix(k, "SONARLESS_") && strings.HasSuffix(k, "_PORT") }
	for _, kv := range os.Environ() {
		if k, v, _ := strings.Cut(kv, "="); isPort(k) && v != "" {
			ports[v] = true
		}
	}
	cfg := os.Getenv("SONARLESS_HOME")
	if cfg == "" {
		if c, err := os.UserConfigDir(); err == nil {
			cfg = filepath.Join(c, "sonarless-mcp")
		}
	}
	if f, err := os.Open(filepath.Join(cfg, "config.env")); err == nil {
		defer f.Close()
		sc := bufio.NewScanner(f)
		for sc.Scan() {
			k, v, _ := strings.Cut(strings.TrimSpace(sc.Text()), "=")
			if v = strings.Trim(strings.TrimSpace(v), `"'`); isPort(strings.TrimSpace(k)) && v != "" {
				ports[v] = true
			}
		}
	}
	return ports
}

// blockRealPorts makes http.DefaultTransport (what every client without its
// own transport uses) refuse to dial those ports on any host.
func blockRealPorts(ports map[string]bool) {
	base, ok := http.DefaultTransport.(*http.Transport)
	if !ok {
		return
	}
	t := base.Clone()
	d := &net.Dialer{Timeout: 30 * time.Second, KeepAlive: 30 * time.Second}
	t.DialContext = func(ctx context.Context, network, addr string) (net.Conn, error) {
		if _, port, err := net.SplitHostPort(addr); err == nil && ports[port] {
			return nil, fmt.Errorf("%s %s: a real sonarless-mcp port; use an httptest server", ReachMarker, addr)
		}
		return d.DialContext(ctx, network, addr)
	}
	http.DefaultTransport = t
}
