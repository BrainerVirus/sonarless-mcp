// Command verifierblobs builds the upgrade verifier helper
// (cmd/sonarless-mcp-verify) for every release platform and writes it,
// gzip-compressed, to internal/update/verifierblob, where release builds
// (`-tags verifierblob`) embed it. See docs/upgrading.md#the-verifier-helper.
//
//	go run ./scripts/verifierblobs          # all six release platforms
//	go run ./scripts/verifierblobs -host    # this machine's platform only
//	go run ./scripts/verifierblobs -check   # fail unless all six are there
//
// Run it from the repository root. The gzip header carries no name or time,
// so the same commit and Go version give the same blobs.
package main

import (
	"compress/gzip"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
)

// Platforms are the release platforms (.goreleaser.yaml builds).
var Platforms = []string{"linux/amd64", "linux/arm64", "darwin/amd64", "darwin/arm64", "windows/amd64", "windows/arm64"}

const (
	pkg    = "./cmd/sonarless-mcp-verify"
	outDir = "internal/update/verifierblob"
	name   = "sonarless-mcp-verify"
)

func main() {
	host := flag.Bool("host", false, "build only for this machine's GOOS/GOARCH")
	check := flag.Bool("check", false, "build nothing; fail unless every release platform's blob is a valid gzip file")
	flag.Parse()
	platforms := Platforms
	if *host {
		platforms = []string{runtime.GOOS + "/" + runtime.GOARCH}
	}
	run := build
	if *check {
		run = checkBlobs
	}
	if err := run(platforms); err != nil {
		fmt.Fprintln(os.Stderr, "verifierblobs:", err)
		os.Exit(1)
	}
}

func build(platforms []string) error {
	if _, err := os.Stat(filepath.FromSlash(pkg)); err != nil {
		return errors.New("run from the repository root")
	}
	tmp, err := os.MkdirTemp("", "verifierblobs-")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(tmp) }()
	for _, p := range platforms {
		goos, goarch, _ := strings.Cut(p, "/")
		bin := filepath.Join(tmp, name+"_"+goos+"_"+goarch)
		cmd := exec.Command("go", "build", "-trimpath", "-ldflags", "-s -w", "-o", bin, pkg)
		cmd.Env = append(os.Environ(), "CGO_ENABLED=0", "GOOS="+goos, "GOARCH="+goarch)
		cmd.Stdout, cmd.Stderr = os.Stderr, os.Stderr
		if err := cmd.Run(); err != nil {
			return fmt.Errorf("go build %s for %s: %w", pkg, p, err)
		}
		out := blobPath(goos, goarch)
		if err := compress(bin, out); err != nil {
			return err
		}
		fmt.Println(filepath.ToSlash(out))
	}
	return nil
}

func blobPath(goos, goarch string) string {
	return filepath.Join(filepath.FromSlash(outDir), name+"_"+goos+"_"+goarch+".gz")
}

// checkBlobs fails unless each platform's blob exists and gunzips to a
// non-trivial file.
func checkBlobs(platforms []string) error {
	var missing []string
	for _, p := range platforms {
		goos, goarch, _ := strings.Cut(p, "/")
		if n, err := gunzippedSize(blobPath(goos, goarch)); err != nil || n < 1<<20 {
			missing = append(missing, filepath.ToSlash(blobPath(goos, goarch)))
		}
	}
	if len(missing) > 0 {
		return fmt.Errorf("missing or invalid verifier helper blobs (run `go run ./scripts/verifierblobs`): %s", strings.Join(missing, ", "))
	}
	return nil
}

func gunzippedSize(path string) (int64, error) {
	f, err := os.Open(path)
	if err != nil {
		return 0, err
	}
	defer func() { _ = f.Close() }()
	zr, err := gzip.NewReader(f)
	if err != nil {
		return 0, err
	}
	return io.Copy(io.Discard, zr)
}

// compress writes src gzip-compressed (best compression, empty header) to dst.
func compress(src, dst string) error {
	raw, err := os.ReadFile(src)
	if err != nil {
		return err
	}
	f, err := os.Create(dst)
	if err != nil {
		return err
	}
	zw, err := gzip.NewWriterLevel(f, gzip.BestCompression)
	if err != nil {
		_ = f.Close()
		return err
	}
	if _, err := zw.Write(raw); err != nil {
		_ = f.Close()
		return err
	}
	if err := zw.Close(); err != nil {
		_ = f.Close()
		return err
	}
	return f.Close()
}
