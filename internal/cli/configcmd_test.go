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
