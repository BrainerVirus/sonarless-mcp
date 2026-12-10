package cli

import (
	"context"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// `ensure` with no gateway up starts `<this binary> serve`. In a test that
// binary is the test binary, which would re-run the suite and spawn again:
// the spawn is refused, names its caller, and nothing starts.
func TestEnsureWithoutAGatewayRefusesToSpawnTheTestBinary(t *testing.T) {
	root := newRootCommand(context.Background())
	root.SetArgs([]string{"ensure"})
	err := root.ExecuteContext(context.Background())
	if err == nil || !strings.Contains(err.Error(), "refusing to spawn the test binary") ||
		!strings.Contains(err.Error(), "mcp.EnsureGateway") {
		t.Fatalf("ensure = %v, want the spawn refused by name of mcp.EnsureGateway", err)
	}
	_ = filepath.WalkDir(os.Getenv("SONARLESS_HOME"), func(p string, d fs.DirEntry, err error) error {
		if err == nil && d.Name() == "gateway.log" {
			t.Errorf("a spawn opened %s", p)
		}
		return nil
	})
}
