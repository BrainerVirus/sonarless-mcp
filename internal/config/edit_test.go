package config

import (
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func TestSetInFileKeepsTheRest(t *testing.T) {
	f := filepath.Join(t.TempDir(), "config.env")
	orig := "# match CI\nSONARLESS_SONARQUBE_VERSION=26.6.0.123539-community\n\nexport SONARLESS_IDLE_TIMEOUT=30m # half an hour\n"
	if err := os.WriteFile(f, []byte(orig), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := SetInFile(f, IdleTimeoutKey, "45m"); err != nil {
		t.Fatal(err)
	}
	if err := SetInFile(f, SonarQubeVersion+"_UNUSED", "x"); err != nil { // any key: SetInFile does not validate
		t.Fatal(err)
	}
	b, _ := os.ReadFile(f)
	want := "# match CI\nSONARLESS_SONARQUBE_VERSION=26.6.0.123539-community\n\nSONARLESS_IDLE_TIMEOUT=45m\nSONARLESS_SONARQUBE_VERSION_UNUSED=x\n"
	if string(b) != want {
		t.Errorf("file:\n%s\nwant:\n%s", b, want)
	}
	if fi, _ := os.Stat(f); runtime.GOOS != "windows" && fi.Mode().Perm() != 0o600 { // Windows has no Unix modes
		t.Errorf("mode %v, want 0600 kept", fi.Mode().Perm())
	}
	vals, err := ReadEnvFile(f)
	if err != nil || vals[IdleTimeoutKey] != "45m" {
		t.Errorf("read back %v, %v", vals, err)
	}
}

func TestSetInFileQuotesWhatReadEnvFileWouldMisread(t *testing.T) {
	f := filepath.Join(t.TempDir(), "config.env")
	for _, v := range []string{"-Xmx64m -XX:+UseSerialGC", "a #b", " padded "} {
		if err := SetInFile(f, MCPJavaOpts, v); err != nil {
			t.Fatal(err)
		}
		vals, err := ReadEnvFile(f)
		if err != nil || vals[MCPJavaOpts] != v {
			t.Errorf("set %q, read back %q (%v)", v, vals[MCPJavaOpts], err)
		}
	}
}

func TestUnsetInFile(t *testing.T) {
	f := filepath.Join(t.TempDir(), "config.env")
	_ = os.WriteFile(f, []byte("A=1\nSONARLESS_IDLE_TIMEOUT=5m\nB=2\n"), 0o644)
	if gone, err := UnsetInFile(f, IdleTimeoutKey); err != nil || !gone {
		t.Fatalf("unset: %v %v", gone, err)
	}
	if b, _ := os.ReadFile(f); string(b) != "A=1\nB=2\n" {
		t.Errorf("file %q", b)
	}
	if gone, _ := UnsetInFile(f, IdleTimeoutKey); gone {
		t.Error("removed twice")
	}
	if gone, err := UnsetInFile(filepath.Join(t.TempDir(), "none.env"), IdleTimeoutKey); gone || err != nil {
		t.Errorf("missing file: %v %v", gone, err)
	}
}

func TestCheckValue(t *testing.T) {
	t.Setenv("SONARLESS_HOME", t.TempDir())
	c, _, err := Load("")
	if err != nil {
		t.Fatal(err)
	}
	cases := []struct {
		name, value string
		project     bool
		wantErr     string
	}{
		{IdleTimeoutKey, "45m", false, ""},
		{"SONARLESS_NOPE", "1", false, "unknown setting"},
		{ServerPort, "eighty", false, "not a port number"},
		{ServerPort, "99999", false, "not a port number (1-65535)"},
		{GatewayPort, "0", false, "not a port number (1-65535)"},
		{MCPPort, "65535", false, ""},
		{AutoUpdate, "nope", false, "is not true or false"},
		{ScanTests, "true", true, ""},
		{IdleTimeoutKey, "-1h", false, "is not a duration"},
		{Scanner, "bazel", true, "is not cli, maven, gradle or dotnet"},
		{MCPEngine, "graal", false, "is not java or native"},
		{WebHeap, "lots", false, "not a heap size"},
		{ServerPort, "9000", true, "machine-wide"},
		{ProjectKey, "acme", true, ""},
	}
	for _, tc := range cases {
		err := c.CheckValue(tc.name, tc.value, tc.project)
		if (tc.wantErr == "") != (err == nil) || (err != nil && !strings.Contains(err.Error(), tc.wantErr)) {
			t.Errorf("%s=%q project=%v: err %v, want %q", tc.name, tc.value, tc.project, err, tc.wantErr)
		}
	}
}
