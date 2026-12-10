package update

import (
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"time"
)

// The verifier helper (cmd/sonarless-mcp-verify) is the only executable that
// links sigstore-go. Release builds embed it, gzip-compressed (-tags
// verifierblob, see verifier_blob_*.go), and run it only to verify a release
// during an upgrade, so the init cost of sigstore-go's ~200 packages stays
// out of every other command. See docs/upgrading.md#the-verifier-helper.

// HelperName is the verifier helper's executable name.
const HelperName = "sonarless-mcp-verify"

// ErrNoVerifier is a build that carries no verifier helper (`go install`,
// plain `go build`): it cannot verify release signatures, so it installs no
// signed release.
var ErrNoVerifier = errors.New("this sonarless-mcp build carries no release signature verifier")

// VerifiedLine is what the helper prints, and all it prints to stdout, when
// the bundle verifies for artifact. Exit status 0 alone is not enough: the
// line names the artifact's digest, so only a helper that read and checked
// these bytes can produce it.
func VerifiedLine(artifact []byte) string {
	sum := sha256.Sum256(artifact)
	return "verified sha256:" + hex.EncodeToString(sum[:]) + "\n"
}

// helperTimeout bounds one helper run, TUF refresh included.
const helperTimeout = 5 * time.Minute

// maxHelper bounds the gunzipped helper.
const maxHelper = 200 << 20

// Helper runs a verifier helper executable at Path, with Args before its own
// --bundle and --artifact flags.
type Helper struct {
	Path string
	Args []string
}

// Verify writes bundle and artifact to a private temp dir and runs the
// helper on them. It succeeds only when the helper exits 0 and prints
// exactly VerifiedLine(artifact).
func (h *Helper) Verify(ctx context.Context, bundle, artifact []byte) error {
	dir, err := os.MkdirTemp("", HelperName+"-in-*")
	if err != nil {
		return fmt.Errorf("%w: %w", errSignature, err)
	}
	defer func() { _ = os.RemoveAll(dir) }()
	bundlePath, artifactPath := filepath.Join(dir, "bundle.json"), filepath.Join(dir, "artifact")
	if err := os.WriteFile(bundlePath, bundle, 0o600); err != nil {
		return fmt.Errorf("%w: %w", errSignature, err)
	}
	if err := os.WriteFile(artifactPath, artifact, 0o600); err != nil {
		return fmt.Errorf("%w: %w", errSignature, err)
	}

	ctx, cancel := context.WithTimeout(ctx, helperTimeout)
	defer cancel()
	args := append(append([]string(nil), h.Args...), "--bundle", bundlePath, "--artifact", artifactPath)
	cmd := exec.CommandContext(ctx, h.Path, args...) //nolint:gosec // Path is the helper written from this binary's own embedded copy
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); err != nil {
		msg := strings.TrimSpace(stderr.String())
		if msg == "" {
			msg = err.Error()
		}
		return fmt.Errorf("%w: %s", errSignature, strings.TrimPrefix(msg, errSignature.Error()+": "))
	}
	if stdout.String() != VerifiedLine(artifact) {
		return fmt.Errorf("%w: %s did not confirm the signature (output %q)", errSignature, HelperName, stdout.String())
	}
	return nil
}

// HasVerifier reports whether this build embeds the verifier helper, so it
// can verify and install signed releases. A var so tests can pretend.
var HasVerifier = func() bool { return verifierBlob != "" }

// Embedded verifies with the helper this build embeds: it writes the helper
// to a new private directory (0700) under Dir (the installed binary's
// directory, which an upgrade must be able to write anyway and which can run
// executables; the system temp dir when Dir is empty or not writable), runs
// it, and removes it. The helper is part of the running binary, whose bytes
// were verified when it was installed, so it needs no check of its own.
type Embedded struct {
	Dir string
	// TUFCache is the directory whose sigstore-tuf subdirectory caches
	// Sigstore's TUF metadata (the cache dir); none when empty.
	TUFCache string
}

// Verify runs the embedded helper; see Embedded.
func (e Embedded) Verify(ctx context.Context, bundle, artifact []byte) error {
	if verifierBlob == "" {
		return fmt.Errorf("%w: %w", errSignature, ErrNoVerifier)
	}
	removeStaleHelpers(e.Dir)
	dir, err := os.MkdirTemp(e.Dir, helperDirPrefix)
	if err != nil && e.Dir != "" {
		dir, err = os.MkdirTemp("", helperDirPrefix)
	}
	if err != nil {
		return fmt.Errorf("%w: %w", errSignature, err)
	}
	defer func() { _ = os.RemoveAll(dir) }()
	exe := filepath.Join(dir, HelperName)
	if runtime.GOOS == "windows" {
		exe += ".exe"
	}
	if err := writeHelper(verifierBlob, exe); err != nil {
		return fmt.Errorf("%w: writing %s: %w", errSignature, HelperName, err)
	}
	var args []string
	if e.TUFCache != "" {
		args = []string{"--tuf-cache", e.TUFCache}
	}
	return (&Helper{Path: exe, Args: args}).Verify(ctx, bundle, artifact)
}

const helperDirPrefix = "." + HelperName + "-*"

// removeStaleHelpers deletes helper dirs an interrupted upgrade left in dir
// (on Windows a just-exited helper can stay locked for a moment, so removal
// can also fail right after a run).
func removeStaleHelpers(dir string) {
	if dir == "" {
		return
	}
	matches, _ := filepath.Glob(filepath.Join(dir, helperDirPrefix))
	for _, m := range matches {
		if fi, err := os.Stat(m); err == nil && fi.IsDir() && time.Since(fi.ModTime()) > time.Hour {
			_ = os.RemoveAll(m)
		}
	}
}

// writeHelper gunzips blob into a new executable file at path.
func writeHelper(blob, path string) error {
	zr, err := gzip.NewReader(strings.NewReader(blob))
	if err != nil {
		return err
	}
	f, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o700) //nolint:gosec // an executable, private to this user
	if err != nil {
		return err
	}
	n, err := io.Copy(f, io.LimitReader(zr, maxHelper+1))
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err == nil && n > maxHelper {
		err = errors.New("helper is too large")
	}
	return err
}
