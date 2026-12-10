package sonar

import (
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
)

func testServer(t *testing.T, env ...string) *Server {
	t.Helper()
	t.Setenv("SONARLESS_HOME", t.TempDir())
	for _, k := range config.Keys {
		t.Setenv(k.Name, "")
	}
	for i := 0; i+1 < len(env); i += 2 {
		t.Setenv(env[i], env[i+1])
	}
	cfg, _, err := config.Load("")
	if err != nil {
		t.Fatal(err)
	}
	return &Server{Cfg: cfg}
}

func TestAOTKey(t *testing.T) {
	opts := []string{"SONAR_WEB_JAVAOPTS=-Xmx256m", "SONAR_CE_JAVAOPTS=-Xmx384m"}
	k := aotKey("sha256:94ee8e7807f7aaaa", opts)
	if k != aotKey("sha256:94ee8e7807f7aaaa", opts) {
		t.Fatal("the key is not stable")
	}
	for name, other := range map[string]string{
		"image": aotKey("sha256:1ddbad7b16f7aaaa", opts),
		"web":   aotKey("sha256:94ee8e7807f7aaaa", []string{"SONAR_WEB_JAVAOPTS=-Xmx192m", opts[1]}),
		"ce":    aotKey("sha256:94ee8e7807f7aaaa", []string{opts[0], "SONAR_CE_JAVAOPTS=-Xmx256m"}),
	} {
		if other == k {
			t.Errorf("another %s gives the same key %s", name, k)
		}
	}
}

func TestAOTSpec(t *testing.T) {
	on := testServer(t).spec()
	if (&Server{Cfg: testServer(t).Cfg}).aotSpec() == "" {
		t.Fatal("the AOT caches are not on by default")
	}
	off := testServer(t, config.ServerAOT, "false")
	if off.aotSpec() != "" {
		t.Error("SONARLESS_SERVER_AOT=false still wraps the entrypoint")
	}
	if off.spec() == on {
		t.Error("turning the AOT caches off does not recreate the container")
	}
}

// runAOTScript runs the wrapper in dir with key k and a fake entrypoint that
// prints the two variables SonarQube reads, and returns that output.
func runAOTScript(t *testing.T, dir, k string) string {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("the wrapper runs in the Linux SonarQube container")
	}
	bash, err := exec.LookPath("bash")
	if err != nil {
		t.Skip("no bash")
	}
	entry := filepath.Join(t.TempDir(), "entrypoint.sh")
	if err := os.WriteFile(entry, []byte("#!/bin/sh\necho \"web=${SONAR_WEB_JAVAADDITIONALOPTS-unset}\"\necho \"ce=${SONAR_CE_JAVAADDITIONALOPTS-unset}\"\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(bash, "-c", aotScript)
	cmd.Env = append(withoutAdditionalOpts(os.Environ()), "AOT_DIR="+dir, aotKeyEnv+"="+k, "AOT_ENTRYPOINT="+entry)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("wrapper: %v\n%s", err, out)
	}
	return string(out)
}

func withoutAdditionalOpts(env []string) []string {
	var out []string
	for _, e := range env {
		if !strings.HasPrefix(e, "SONAR_WEB_JAVAADDITIONALOPTS=") && !strings.HasPrefix(e, "SONAR_CE_JAVAADDITIONALOPTS=") {
			out = append(out, e)
		}
	}
	return out
}

func touch(t *testing.T, path, content string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func TestAOTScriptTrainsWithoutACache(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "aot") // created by the wrapper
	out := runAOTScript(t, dir, "k1")
	for _, want := range []string{
		"web=-XX:AOTCacheOutput=" + dir + "/k1-web.aot\n",
		"ce=-XX:AOTCacheOutput=" + dir + "/k1-ce.aot\n",
	} {
		if !strings.Contains(out, want) {
			t.Errorf("missing %q in\n%s", want, out)
		}
	}
}

func TestAOTScriptMapsItsCacheAndDropsTheRest(t *testing.T) {
	dir := t.TempDir()
	touch(t, filepath.Join(dir, "k1-web.aot"), "cache")
	touch(t, filepath.Join(dir, "k1-ce.aot"), "") // an empty file is no cache
	touch(t, filepath.Join(dir, "k0-web.aot"), "another key's cache")
	touch(t, filepath.Join(dir, "k1-web.aot.config"), "a killed training's leftover")
	out := runAOTScript(t, dir, "k1")
	if !strings.Contains(out, "web=-XX:AOTCache="+dir+"/k1-web.aot -XX:+VerifySharedSpaces\n") {
		t.Errorf("the web server does not map its cache:\n%s", out)
	}
	if !strings.Contains(out, "ce=-XX:AOTCacheOutput="+dir+"/k1-ce.aot\n") {
		t.Errorf("the compute engine does not train over an empty file:\n%s", out)
	}
	left, _ := filepath.Glob(filepath.Join(dir, "*"))
	if len(left) != 1 || filepath.Base(left[0]) != "k1-web.aot" {
		t.Errorf("left %v, want only k1-web.aot", left)
	}
}

func TestAOTScriptOffForADay(t *testing.T) {
	dir := t.TempDir()
	off := filepath.Join(dir, "k1.off")
	touch(t, off, "")
	touch(t, filepath.Join(dir, "k1.rejected"), "")
	if out := runAOTScript(t, dir, "k1"); !strings.Contains(out, "web=unset") || !strings.Contains(out, "ce=unset") {
		t.Errorf("a fresh off mark still trains or maps:\n%s", out)
	}
	old := time.Now().Add(-aotOffFor - time.Hour)
	if err := os.Chtimes(off, old, old); err != nil {
		t.Fatal(err)
	}
	if out := runAOTScript(t, dir, "k1"); !strings.Contains(out, "web=-XX:AOTCacheOutput=") {
		t.Errorf("an off mark older than a day does not train again:\n%s", out)
	}
	if _, err := os.Stat(off); !os.IsNotExist(err) {
		t.Error("the expired off mark is still there")
	}
}
