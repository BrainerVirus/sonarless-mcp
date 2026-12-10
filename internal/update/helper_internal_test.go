package update

import (
	"bytes"
	"compress/gzip"
	"context"
	"os"
	"path/filepath"
	"testing"
	"time"
)

// TestEmbeddedRunsTheHelper embeds this test binary as the helper (gzip, as
// scripts/verifier-blobs.sh writes it); TestMain in helper_test.go turns it
// into a fake helper that confirms or refuses.
func TestEmbeddedRunsTheHelper(t *testing.T) {
	self, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	raw, err := os.ReadFile(self)
	if err != nil {
		t.Fatal(err)
	}
	var gz bytes.Buffer
	zw, _ := gzip.NewWriterLevel(&gz, gzip.BestSpeed)
	_, _ = zw.Write(raw)
	_ = zw.Close()
	old := verifierBlob
	verifierBlob = gz.String()
	t.Cleanup(func() { verifierBlob = old })
	const env = "SONARLESS_TEST_FAKE_VERIFY_HELPER"
	t.Setenv(env, "confirm")

	dir := t.TempDir()
	stale := filepath.Join(dir, "."+HelperName+"-stale")
	if err := os.Mkdir(stale, 0o700); err != nil {
		t.Fatal(err)
	}
	past := time.Now().Add(-2 * time.Hour)
	_ = os.Chtimes(stale, past, past)

	if !HasVerifier() {
		t.Fatal("HasVerifier = false with a blob")
	}
	if err := (Embedded{Dir: dir}).Verify(context.Background(), []byte("{}"), []byte("sums")); err != nil {
		t.Fatalf("given an embedded helper that confirms, it verifies: %v", err)
	}
	if entries, _ := os.ReadDir(dir); len(entries) != 0 {
		t.Errorf("left %v in the binary's directory, want the helper and the stale dir removed", entries)
	}

	t.Setenv(env, "refuse")
	if err := (Embedded{Dir: dir}).Verify(context.Background(), []byte("{}"), []byte("sums")); err == nil {
		t.Error("given an embedded helper that refuses, it verified")
	}

	t.Run("given an unwritable directory, it falls back to the temp dir", func(t *testing.T) {
		t.Setenv(env, "confirm")
		missing := filepath.Join(t.TempDir(), "gone")
		if err := (Embedded{Dir: missing}).Verify(context.Background(), []byte("{}"), []byte("sums")); err != nil {
			t.Fatal(err)
		}
	})
}

func TestWriteHelperRefusesGarbage(t *testing.T) {
	if err := writeHelper("not gzip", filepath.Join(t.TempDir(), "h")); err == nil {
		t.Fatal("wrote a helper from a blob that is not gzip")
	}
}
