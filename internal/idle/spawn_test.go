package idle

import (
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

// A test binary never starts itself as a daemon: the child would re-run the
// suite and spawn again.
func TestSpawnRefusesTheTestBinary(t *testing.T) {
	cfg := procsCfg(t)
	err := Spawn(cfg, "watcher.log", "daemon")
	if err == nil || !strings.Contains(err.Error(), "refusing to spawn the test binary") ||
		!strings.Contains(err.Error(), "daemon") || !strings.Contains(err.Error(), "idle.TestSpawnRefusesTheTestBinary") {
		t.Fatalf("Spawn = %v, want a refusal naming the args and the caller", err)
	}
	if _, err := os.Stat(filepath.Join(cfg.CacheDir, "watcher.log")); !os.IsNotExist(err) {
		t.Errorf("the refused spawn opened its log: %v", err)
	}
}

// A test that sets TestSpawn sees the spawn instead.
func TestTestSpawnReplacesTheSpawn(t *testing.T) {
	var got []string
	TestSpawn = func(exe, logName string, args ...string) error {
		got = append([]string{logName}, args...)
		return nil
	}
	t.Cleanup(func() { TestSpawn = nil })
	if err := Spawn(procsCfg(t), "gateway.log", "serve"); err != nil {
		t.Fatal(err)
	}
	if want := []string{"gateway.log", "serve"}; !slices.Equal(got, want) {
		t.Errorf("TestSpawn got %q, want %q", got, want)
	}
}
