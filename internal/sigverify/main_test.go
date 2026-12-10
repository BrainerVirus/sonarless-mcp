package sigverify_test

import (
	"os"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/testenv"
)

// TestMain keeps every test away from the real docker, home and ports.
func TestMain(m *testing.M) { os.Exit(testenv.Guard(m)) }
