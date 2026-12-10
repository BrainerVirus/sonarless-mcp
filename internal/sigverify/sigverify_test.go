package sigverify_test

import (
	"errors"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/sigverify"
	"github.com/BrainerVirus/sonarless-mcp/internal/update/updatetest"
)

func TestVerifyBundle(t *testing.T) {
	s := updatetest.NewSigstore(t)
	sums := []byte("0123  sonarless-mcp_linux_amd64.tar.gz\n")
	good := s.Sign(sums, updatetest.ReleaseSubject, updatetest.GitHubIssuer)

	t.Run("given the release workflow's signature, it verifies", func(t *testing.T) {
		if err := sigverify.VerifyBundle(good, sums, s.Trust()); err != nil {
			t.Fatal(err)
		}
	})
	t.Run("given only a transparency log entry for the time, it verifies", func(t *testing.T) {
		b := s.SignTlogOnly(sums, updatetest.ReleaseSubject, updatetest.GitHubIssuer)
		if err := sigverify.VerifyBundle(b, sums, s.Trust()); err != nil {
			t.Fatal(err)
		}
	})

	other := updatetest.NewSigstore(t)
	for name, tc := range map[string]struct {
		bundle, artifact []byte
		trust            sigverify.Trust
	}{
		"a changed file": {good, append([]byte("x"), sums...), s.Trust()},
		"another workflow": {s.Sign(sums, "https://github.com/BrainerVirus/sonarless-mcp/.github/workflows/ci.yml@refs/heads/main",
			updatetest.GitHubIssuer), sums, s.Trust()},
		"a tag ref":                 {s.Sign(sums, "https://github.com/BrainerVirus/sonarless-mcp/.github/workflows/release.yml@refs/tags/v1.0.0", updatetest.GitHubIssuer), sums, s.Trust()},
		"another issuer":            {s.Sign(sums, updatetest.ReleaseSubject, "https://accounts.example.com"), sums, s.Trust()},
		"an untrusted CA":           {other.Sign(sums, updatetest.ReleaseSubject, updatetest.GitHubIssuer), sums, s.Trust()},
		"an SCT-less cert":          {good, sums, sigverify.Trust{Material: s.VS, Identity: s.Trust().Identity}},
		"no trusted root":           {good, sums, sigverify.Trust{Identity: s.Trust().Identity}},
		"no identity":               {good, sums, sigverify.Trust{Material: s.VS, NoSCT: true}},
		"a bundle that is not JSON": {[]byte("not json"), sums, s.Trust()},
	} {
		t.Run("given "+name+", it refuses", func(t *testing.T) {
			err := sigverify.VerifyBundle(tc.bundle, tc.artifact, tc.trust)
			if !errors.Is(err, sigverify.ErrSignature) {
				t.Fatalf("err = %v, want ErrSignature", err)
			}
		})
	}
}
