package sonar

import (
	"context"
	"io"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/testenv"
)

// TestEnsureWithoutAFakeNeverReachesDocker runs the path that once recreated
// a real sonarless-server container from a unit test: with no fake docker
// installed, it must stop at the guard's trap.
func TestEnsureWithoutAFakeNeverReachesDocker(t *testing.T) {
	cfg, _, err := config.Load("")
	if err != nil {
		t.Fatal(err)
	}
	if got := cfg.ServerContainer(); !strings.HasPrefix(got, "gotest") {
		t.Fatalf("server container = %q, want the test instance's", got)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	start := time.Now()
	err = (&Server{Cfg: cfg, Log: io.Discard}).Ensure(ctx)
	if err == nil || !strings.Contains(err.Error(), testenv.TrapMarker+" docker version") {
		t.Fatalf("Ensure = %v, want the trap's %q", err, testenv.TrapMarker)
	}
	if d := time.Since(start); d > 10*time.Second {
		t.Errorf("Ensure took %s to fail, want fast", d)
	}
}
