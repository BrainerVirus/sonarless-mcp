package main

import (
	"os"
	"os/exec"
	"strings"
	"testing"
)

// heavyDeps are the module prefixes sigstore-go pulled into every
// sonarless-mcp run, the stdio bridge included: about 200 packages whose
// inits cost every start milliseconds and megabytes. Only
// cmd/sonarless-mcp-verify, which release builds embed and run during an
// upgrade, may link them (docs/upgrading.md#the-verifier-helper).
var heavyDeps = []string{
	"github.com/sigstore/",
	"github.com/theupdateframework/",
	"github.com/go-openapi/",
	"github.com/asaskevich/govalidator",
	"google.golang.org/grpc",
	"google.golang.org/protobuf",
}

func TestSonarlessMCPDoesNotLinkSigstore(t *testing.T) {
	if testing.Short() {
		t.Skip("runs go list")
	}
	for _, platform := range []string{"linux/amd64", "darwin/arm64", "windows/amd64"} {
		for _, tags := range []string{"", "verifierblob"} {
			t.Run(platform+" tags="+tags, func(t *testing.T) {
				goos, goarch, _ := strings.Cut(platform, "/")
				// -e: without scripts/verifier-blobs.sh the release tag's
				// embed files are missing, which changes no import.
				cmd := exec.Command("go", "list", "-e", "-deps", "-tags", tags, ".")
				cmd.Env = append(os.Environ(), "GOOS="+goos, "GOARCH="+goarch, "CGO_ENABLED=0")
				out, err := cmd.Output()
				if err != nil {
					t.Fatalf("go list: %v", err)
				}
				pkgs := strings.Fields(string(out))
				if len(pkgs) < 50 {
					t.Fatalf("go list returned %d packages, want the full graph", len(pkgs))
				}
				for _, p := range pkgs {
					for _, h := range heavyDeps {
						if strings.HasPrefix(p, h) {
							t.Errorf("cmd/sonarless-mcp links %s; keep sigstore-go behind cmd/sonarless-mcp-verify", p)
						}
					}
				}
			})
		}
	}

	t.Run("the helper does link sigstore-go (the check above can fail)", func(t *testing.T) {
		out, err := exec.Command("go", "list", "-deps", "../sonarless-mcp-verify").Output()
		if err != nil {
			t.Fatalf("go list: %v", err)
		}
		if !strings.Contains(string(out), "github.com/sigstore/sigstore-go/pkg/verify") {
			t.Error("cmd/sonarless-mcp-verify does not link sigstore-go/pkg/verify")
		}
	})
}
