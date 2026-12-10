package cli

import (
	"bytes"
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func runConfig(t *testing.T, args ...string) (string, error) {
	t.Helper()
	root := newRootCommand(context.Background())
	var out bytes.Buffer
	root.SetOut(&out)
	root.SetErr(&out)
	root.SetArgs(append([]string{"config"}, args...))
	err := root.ExecuteContext(context.Background())
	return out.String(), err
}

func TestConfigSetGetUnset(t *testing.T) {
	home := t.TempDir()
	t.Setenv("SONARLESS_HOME", home)
	unsetenv(t, "SONARLESS_IDLE_TIMEOUT", "SONARLESS_MCP_JAVA_OPTS")
	file := filepath.Join(home, "config.env")

	if _, err := runConfig(t, "set", "SONARLESS_IDLE_TIMEOUT", "45m"); err != nil {
		t.Fatal(err)
	}
	// A value that looks like flags is taken as it is.
	if _, err := runConfig(t, "set", "SONARLESS_MCP_JAVA_OPTS", "-Xmx64m -XX:+UseSerialGC"); err != nil {
		t.Fatal(err)
	}
	b, _ := os.ReadFile(file)
	if !strings.Contains(string(b), "SONARLESS_IDLE_TIMEOUT=45m\n") || !strings.Contains(string(b), "SONARLESS_MCP_JAVA_OPTS=-Xmx64m -XX:+UseSerialGC\n") {
		t.Fatalf("config.env:\n%s", b)
	}
	if out, err := runConfig(t, "get", "SONARLESS_IDLE_TIMEOUT"); err != nil || strings.TrimSpace(out) != "45m" {
		t.Errorf("get: %q %v", out, err)
	}
	for _, bad := range [][]string{{"set", "SONARLESS_SERVER_PORT", "eighty"}, {"set", "SONARLESS_TYPO", "1"}, {"set", "--project", "SONARLESS_SERVER_PORT", "9100"}} {
		if _, err := runConfig(t, bad...); err == nil {
			t.Errorf("%v accepted", bad)
		}
	}
	if after, _ := os.ReadFile(file); !bytes.Equal(after, b) {
		t.Errorf("a refused value changed the file:\n%s", after)
	}
	if _, err := runConfig(t, "unset", "SONARLESS_IDLE_TIMEOUT"); err != nil {
		t.Fatal(err)
	}
	if out, _ := runConfig(t, "get", "SONARLESS_IDLE_TIMEOUT"); strings.TrimSpace(out) != "30m" {
		t.Errorf("after unset: %q, want the 30m default", out)
	}
}

func TestConfigSetFixesABadValueAlreadyInTheFile(t *testing.T) {
	home := t.TempDir()
	t.Setenv("SONARLESS_HOME", home)
	unsetenv(t, "SONARLESS_IDLE_TIMEOUT", "SONARLESS_WEB_HEAP")
	file := filepath.Join(home, "config.env")
	if err := os.WriteFile(file, []byte("SONARLESS_IDLE_TIMEOUT=bogus\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	// Another key can be set while the bad line is there...
	if _, err := runConfig(t, "set", "SONARLESS_WEB_HEAP", "192m"); err != nil {
		t.Fatalf("set another key: %v", err)
	}
	// ...and the bad value itself can be fixed.
	if _, err := runConfig(t, "set", "SONARLESS_IDLE_TIMEOUT", "10m"); err != nil {
		t.Fatalf("fix the bad value: %v", err)
	}
	if b, _ := os.ReadFile(file); string(b) != "SONARLESS_IDLE_TIMEOUT=10m\nSONARLESS_WEB_HEAP=192m\n" {
		t.Errorf("config.env:\n%s", b)
	}
}

// badPortHome is an isolated home whose config.env holds an invalid
// SONARLESS_SERVER_PORT (invented value).
func badPortHome(t *testing.T) string {
	t.Helper()
	home := t.TempDir()
	t.Setenv("SONARLESS_HOME", home)
	unsetenv(t, "SONARLESS_SERVER_PORT", "SONARLESS_MCP_PORT", "SONARLESS_GATEWAY_PORT")
	t.Chdir(t.TempDir())
	if err := os.WriteFile(filepath.Join(home, "config.env"), []byte("SONARLESS_SERVER_PORT=99999\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	return home
}

// Every command loads its config through load: an invalid port stops it
// before it can reach anything on the default port.
func TestGivenAnInvalidPortWhenACommandLoadsTheConfigThenItFails(t *testing.T) {
	home := badPortHome(t)
	_, err := load("", false)
	if err == nil {
		t.Fatal("load accepted SONARLESS_SERVER_PORT=99999")
	}
	for _, want := range []string{`SONARLESS_SERVER_PORT="99999"`, filepath.Join(home, "config.env"), "1-65535"} {
		if !strings.Contains(err.Error(), want) {
			t.Errorf("error %q does not name %q", err, want)
		}
	}
	if exitCode(err) != 1 {
		t.Errorf("exit %d, want 1", exitCode(err))
	}

	t.Setenv("SONARLESS_GATEWAY_PORT", "port") // the environment too
	_ = os.Remove(filepath.Join(home, "config.env"))
	if _, err := load("", true); err == nil || !strings.Contains(err.Error(), `SONARLESS_GATEWAY_PORT="port" (from env)`) {
		t.Errorf("env: err %v", err)
	}
}

// config, config get, set and unset still run: they show and repair it.
func TestGivenAnInvalidPortWhenConfigRunsThenItShowsAndRepairsIt(t *testing.T) {
	home := badPortHome(t)
	file := filepath.Join(home, "config.env")

	out, err := runConfig(t)
	if err == nil || !strings.Contains(err.Error(), `SONARLESS_SERVER_PORT="99999"`) {
		t.Errorf("config: err %v, want the bad port", err)
	}
	if !strings.Contains(out, "SONARLESS_SERVER_PORT") || !strings.Contains(out, "99999") || !strings.Contains(out, file) {
		t.Errorf("config does not show the bad value and its file:\n%s", out)
	}
	if strings.Contains(out, "9234") {
		t.Errorf("config shows the default port:\n%s", out)
	}

	out, err = runConfig(t, "get", "SONARLESS_SERVER_PORT")
	if err == nil || strings.TrimSpace(out) != "99999" {
		t.Errorf("get: %q %v, want the bad value and an error", out, err)
	}

	if _, err := runConfig(t, "set", "SONARLESS_SERVER_PORT", "19234"); err != nil {
		t.Fatalf("set cannot repair the port: %v", err)
	}
	if out, err := runConfig(t, "get", "SONARLESS_SERVER_PORT"); err != nil || strings.TrimSpace(out) != "19234" {
		t.Errorf("after set: %q %v", out, err)
	}

	_ = os.WriteFile(file, []byte("SONARLESS_SERVER_PORT=99999\n"), 0o644)
	if _, err := runConfig(t, "unset", "SONARLESS_SERVER_PORT"); err != nil {
		t.Fatalf("unset cannot repair the port: %v", err)
	}
	if _, err := runConfig(t); err != nil {
		t.Errorf("config after unset: %v", err)
	}
}
