package update_test

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/testenv"
	"github.com/BrainerVirus/sonarless-mcp/internal/update"
	"github.com/BrainerVirus/sonarless-mcp/internal/update/updatetest"
)

// fakeHelperEnv makes this test binary act as a verifier helper that answers
// in the named way (see TestMain).
const fakeHelperEnv = "SONARLESS_TEST_FAKE_VERIFY_HELPER"

func TestMain(m *testing.M) {
	if mode := os.Getenv(fakeHelperEnv); mode != "" {
		os.Exit(fakeHelper(mode, os.Args[1:]))
	}
	os.Exit(testenv.Guard(m))
}

func fakeHelper(mode string, args []string) int {
	artifact := ""
	for i, a := range args {
		if a == "--artifact" && i+1 < len(args) {
			artifact = args[i+1]
		}
	}
	data, _ := os.ReadFile(artifact)
	switch mode {
	case "confirm":
		fmt.Print(update.VerifiedLine(data))
		return 0
	case "silent-success":
		return 0
	case "wrong-digest":
		fmt.Print(update.VerifiedLine(append(data, 'x')))
		return 0
	case "extra-output":
		fmt.Print(update.VerifiedLine(data) + "and more\n")
		return 0
	case "confirm-then-fail":
		fmt.Print(update.VerifiedLine(data))
		fmt.Fprintln(os.Stderr, "signature verification failed: boom")
		return 1
	case "refuse":
		fmt.Fprintln(os.Stderr, "signature verification failed: certificate identity mismatch")
		return 1
	}
	return 3
}

func newFakeHelper(t *testing.T, mode string) *update.Helper {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv(fakeHelperEnv, mode)
	t.Setenv(testenv.SelfExecOK, "1") // this binary is the helper on purpose
	return &update.Helper{Path: exe}
}

func TestHelperAcceptsOnlyAConfirmation(t *testing.T) {
	ctx := context.Background()
	artifact := []byte("0123  sonarless-mcp_linux_amd64.tar.gz\n")

	t.Run("given a helper that confirms this artifact's digest, it verifies", func(t *testing.T) {
		if err := newFakeHelper(t, "confirm").Verify(ctx, []byte("{}"), artifact); err != nil {
			t.Fatal(err)
		}
	})
	for _, mode := range []string{"silent-success", "wrong-digest", "extra-output", "confirm-then-fail", "refuse"} {
		t.Run("given a helper that answers "+mode+", it refuses", func(t *testing.T) {
			err := newFakeHelper(t, mode).Verify(ctx, []byte("{}"), artifact)
			if err == nil || !strings.HasPrefix(err.Error(), "signature verification failed: ") {
				t.Fatalf("err = %v, want a signature failure", err)
			}
			if mode == "refuse" && err.Error() != "signature verification failed: certificate identity mismatch" {
				t.Errorf("err = %v, want the helper's reason once", err)
			}
		})
	}
	t.Run("given a helper that does not exist, it refuses", func(t *testing.T) {
		h := &update.Helper{Path: filepath.Join(t.TempDir(), update.HelperName)}
		if err := h.Verify(ctx, []byte("{}"), artifact); err == nil {
			t.Fatal("verified without a helper")
		}
	})
}

// An Upgrader with no Verifier runs the embedded helper; a build without one
// (this test binary has no -tags verifierblob) refuses every signed release
// and leaves the binary as it was.
func TestUpgradeWithoutTheHelperRefuses(t *testing.T) {
	if update.HasVerifier() {
		t.Skip("this test binary embeds the helper")
	}
	fx := newFixture(t, "1.0.0", &updatetest.Release{Version: "1.1.0"})
	fx.u.Verifier = nil
	_, err := fx.u.Upgrade(context.Background(), "", false)
	if !errors.Is(err, update.ErrRefused) || !errors.Is(err, update.ErrNoVerifier) || !strings.Contains(err.Error(), "was not changed") {
		t.Fatalf("err = %v, want a refusal for the missing verifier", err)
	}
	fx.assertUnchanged(t, "1.0.0")
}

func TestDownloaderWithoutVerifierRefuses(t *testing.T) {
	srv := updatetest.NewServer(t, updatetest.NewSigstore(t), &updatetest.Release{Version: "1.1.0"})
	rel, err := (&update.Client{HTTP: srv.Client(), APIURL: srv.URL}).Latest(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	d := &update.Downloader{HTTP: srv.Client(), GOOS: "linux", GOARCH: "amd64", Sleep: func(context.Context, time.Duration) error { return nil }}
	if _, _, err := d.Binary(context.Background(), rel, false); !errors.Is(err, update.ErrRefused) {
		t.Fatalf("err = %v, want ErrRefused", err)
	}
}

func TestEnabledNeedsTheHelper(t *testing.T) {
	t.Setenv(config.HomeEnv, t.TempDir())
	t.Setenv(config.AutoUpdate, "true")
	cfg, _, err := config.Load("")
	if err != nil {
		t.Fatal(err)
	}
	updatetest.PretendHelper(t, true)
	if !update.Enabled(cfg, "1.0.0") {
		t.Fatal("a release build with the helper is not enabled")
	}
	updatetest.PretendHelper(t, false)
	if update.Enabled(cfg, "1.0.0") {
		t.Error("a build without the helper upgrades itself in the background")
	}
}

// The real helper, built from cmd/sonarless-mcp-verify and run as the
// upgrade runs it, on the v0.19.0 release's real signature, offline against
// the trusted root snapshot next to it.
func TestRealHelper(t *testing.T) {
	if testing.Short() {
		t.Skip("builds cmd/sonarless-mcp-verify")
	}
	exe := filepath.Join(t.TempDir(), update.HelperName)
	if runtime.GOOS == "windows" {
		exe += ".exe"
	}
	build := exec.Command("go", "build", "-o", exe, "../../cmd/sonarless-mcp-verify")
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("go build: %v\n%s", err, out)
	}
	dir := filepath.Join("..", "sigverify", "testdata", "v0.19.0")
	read := func(name string) []byte {
		b, err := os.ReadFile(filepath.Join(dir, name))
		if err != nil {
			t.Fatal(err)
		}
		return b
	}
	bundle, checksums := read("checksums.txt.sigstore.json"), read("checksums.txt")
	root, err := filepath.Abs(filepath.Join(dir, "trusted_root.json"))
	if err != nil {
		t.Fatal(err)
	}
	h := &update.Helper{Path: exe, Args: []string{"--trusted-root", root}}

	t.Run("given the v0.19.0 release signature, it verifies", func(t *testing.T) {
		if err := h.Verify(context.Background(), bundle, checksums); err != nil {
			t.Fatal(err)
		}
	})
	t.Run("given a changed checksums file, it refuses", func(t *testing.T) {
		tampered := bytes.Replace(checksums, []byte("linux_amd64"), []byte("linux_arm64"), 1)
		if err := h.Verify(context.Background(), bundle, tampered); err == nil {
			t.Fatal("a tampered checksums file verified")
		}
	})
	t.Run("given a bundle from the fake Sigstore, it refuses", func(t *testing.T) {
		s := updatetest.NewSigstore(t)
		fake := s.Sign(checksums, updatetest.ReleaseSubject, updatetest.GitHubIssuer)
		if err := h.Verify(context.Background(), fake, checksums); err == nil {
			t.Fatal("a bundle from an untrusted Sigstore verified")
		}
	})
}
