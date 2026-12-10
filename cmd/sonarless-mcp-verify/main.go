// Command sonarless-mcp-verify checks that a Sigstore bundle is a keyless
// signature of a file by sonarless-mcp's release workflow
// (update.ReleaseIdentity), against Sigstore's public-good trusted root
// fetched through TUF.
//
// It is not shipped on its own: release builds of sonarless-mcp embed it and
// run it during an upgrade, so that only the upgrade links sigstore-go (see
// docs/upgrading.md#the-verifier-helper). On success it prints
// update.VerifiedLine and exits 0; on any failure it prints the reason to
// stderr and exits 1. The signer identity is compiled in; no flag changes it
// or turns off a check.
package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"os"

	"github.com/sigstore/sigstore-go/pkg/root"

	"github.com/BrainerVirus/sonarless-mcp/internal/sigverify"
	"github.com/BrainerVirus/sonarless-mcp/internal/update"
)

func main() { os.Exit(run(os.Args[1:], os.Stdout, os.Stderr)) }

func run(args []string, stdout, stderr io.Writer) int {
	fs := flag.NewFlagSet(update.HelperName, flag.ContinueOnError)
	fs.SetOutput(stderr)
	bundlePath := fs.String("bundle", "", "Sigstore bundle `file` (cosign sign-blob --bundle)")
	artifactPath := fs.String("artifact", "", "signed `file`")
	tufCache := fs.String("tuf-cache", "", "`dir` whose sigstore-tuf subdirectory caches Sigstore's TUF metadata")
	// Tests only: verify offline against a trusted root snapshot.
	// sonarless-mcp never passes it.
	rootPath := fs.String("trusted-root", "", "trusted_root.json `file` instead of Sigstore's TUF repository (tests)")
	if err := fs.Parse(args); err != nil {
		return 1
	}
	if fs.NArg() != 0 {
		_, _ = fmt.Fprintf(stderr, "unexpected arguments: %q\n", fs.Args())
		return 1
	}
	if err := verify(*bundlePath, *artifactPath, *tufCache, *rootPath, stdout); err != nil {
		_, _ = fmt.Fprintln(stderr, err)
		return 1
	}
	return 0
}

func verify(bundlePath, artifactPath, tufCache, rootPath string, stdout io.Writer) error {
	if bundlePath == "" || artifactPath == "" {
		return errors.New("usage: " + update.HelperName + " --bundle FILE --artifact FILE")
	}
	bundle, err := os.ReadFile(bundlePath)
	if err != nil {
		return err
	}
	artifact, err := os.ReadFile(artifactPath)
	if err != nil {
		return err
	}
	var material root.TrustedMaterial
	if rootPath != "" {
		if material, err = root.NewTrustedRootFromPath(rootPath); err != nil {
			return fmt.Errorf("%w: %w", sigverify.ErrSignature, err)
		}
	} else if material, err = sigverify.PublicGoodTrustedRoot(tufCache); err != nil {
		return err
	}
	trust := sigverify.Trust{Material: material, Identity: update.ReleaseIdentity}
	if err := sigverify.VerifyBundle(bundle, artifact, trust); err != nil {
		return err
	}
	_, err = io.WriteString(stdout, update.VerifiedLine(artifact))
	return err
}
