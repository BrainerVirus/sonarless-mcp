package main

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/update"
)

const testdata = "../../internal/sigverify/testdata/v0.19.0"

func TestRun(t *testing.T) {
	bundle := filepath.Join(testdata, "checksums.txt.sigstore.json")
	sums := filepath.Join(testdata, "checksums.txt")
	root := []string{"--trusted-root", filepath.Join(testdata, "trusted_root.json")}

	t.Run("given the v0.19.0 release signature, it prints the confirmation and exits 0", func(t *testing.T) {
		var out, errOut bytes.Buffer
		code := run(append(root, "--bundle", bundle, "--artifact", sums), &out, &errOut)
		data, _ := os.ReadFile(sums)
		if code != 0 || out.String() != update.VerifiedLine(data) {
			t.Fatalf("exit %d, stdout %q, stderr %q", code, out.String(), errOut.String())
		}
	})

	t.Run("given another file, it prints nothing to stdout and exits 1", func(t *testing.T) {
		other := filepath.Join(t.TempDir(), "other")
		if err := os.WriteFile(other, []byte("tampered"), 0o600); err != nil {
			t.Fatal(err)
		}
		var out, errOut bytes.Buffer
		code := run(append(root, "--bundle", bundle, "--artifact", other), &out, &errOut)
		if code != 1 || out.Len() != 0 || !strings.HasPrefix(errOut.String(), "signature verification failed") {
			t.Fatalf("exit %d, stdout %q, stderr %q", code, out.String(), errOut.String())
		}
	})

	for name, args := range map[string][]string{
		"no flags":      nil,
		"no --artifact": {"--bundle", bundle},
		"an unknown flag (no way to change the identity)": {"--identity", "x", "--bundle", bundle, "--artifact", sums},
		"a stray argument": append(append([]string(nil), root...), "--bundle", bundle, "--artifact", sums, "extra"),
	} {
		t.Run("given "+name+", it exits 1", func(t *testing.T) {
			var out, errOut bytes.Buffer
			if code := run(args, &out, &errOut); code != 1 || out.Len() != 0 {
				t.Fatalf("exit %d, stdout %q", code, out.String())
			}
		})
	}
}
