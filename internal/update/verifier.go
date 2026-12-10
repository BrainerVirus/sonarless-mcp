package update

import (
	"context"
	"errors"
)

// Identity is the signer a bundle's Fulcio certificate must name.
type Identity struct {
	Issuer        string // OIDC issuer, matched exactly
	SubjectRegexp string // certificate SAN (for GitHub Actions, the workflow URI)
}

// ReleaseIdentity is this repository's release workflow on GitHub Actions.
// semantic-release cuts a version from a push to main (not from a tag push),
// so the workflow runs, and signs, as refs/heads/main.
var ReleaseIdentity = Identity{
	Issuer:        "https://token.actions.githubusercontent.com",
	SubjectRegexp: `^https://github\.com/BrainerVirus/sonarless-mcp/\.github/workflows/release\.yml@refs/heads/main$`,
}

// Verifier checks that bundle is a Sigstore keyless signature of artifact by
// ReleaseIdentity. Any failure is an error.
type Verifier interface {
	Verify(ctx context.Context, bundle, artifact []byte) error
}

// VerifierFunc adapts a function to Verifier.
type VerifierFunc func(ctx context.Context, bundle, artifact []byte) error

// Verify calls f.
func (f VerifierFunc) Verify(ctx context.Context, bundle, artifact []byte) error {
	return f(ctx, bundle, artifact)
}

var errSignature = errors.New("signature verification failed")
