package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// fakeRepo writes the pinned files the way the real repo holds them.
func fakeRepo(t *testing.T) string {
	t.Helper()
	root := t.TempDir()
	files := map[string]string{
		configFile: `pub const KEYS: &[Key] = &[
    key(
        SONARQUBE_VERSION,
        "26.6.0.123539-community",
        "SonarQube image tag",
    ),
    project_key(SCANNER_IMAGE, "sonarsource/sonar-scanner-cli:12.4", "sonar-scanner CLI image"),
];
`,
		configDoc: "SONARLESS_SONARQUBE_VERSION=26.6.0.123539-community\n" +
			"| `SONARLESS_SONARQUBE_VERSION` | `26.6.0.123539-community` | tag |\n" +
			"| `SONARLESS_SCANNER_IMAGE` | `sonarsource/sonar-scanner-cli:12.4` | image |\n",
		toolchainFile: "[toolchain]\nchannel = \"1.100.1\"\ncomponents = [\"clippy\"]\n",
		releaseFile: `      - uses: sigstore/cosign-installer@abc # v4.1.2
        with:
          cosign-release: v3.1.4
      - uses: goreleaser/goreleaser-action@def # v7.3.0
        with:
          distribution: goreleaser
          version: v2.19.0 # exact, never a range
`,
	}
	for name, body := range files {
		p := filepath.Join(root, name)
		if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(p, []byte(body), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	return root
}

func TestReadPins(t *testing.T) {
	p, err := readPins(fakeRepo(t))
	if err != nil {
		t.Fatal(err)
	}
	want := Pins{SonarQube: "26.6.0.123539-community", Scanner: "12.4", Rust: "1.100.1", GoReleaser: "v2.19.0", Cosign: "v3.1.4"}
	if p != want {
		t.Errorf("pins = %+v, want %+v", p, want)
	}
	if p.ScannerImage() != "sonarsource/sonar-scanner-cli:12.4" {
		t.Errorf("scanner image %q", p.ScannerImage())
	}
}

// TestReadPinsRealRepo keeps the patterns in step with the real files.
func TestReadPinsRealRepo(t *testing.T) {
	if _, err := readPins(filepath.Join("..", "..")); err != nil {
		t.Fatal(err)
	}
}

func TestApplyBumps(t *testing.T) {
	root := fakeRepo(t)
	bumps := []Bump{
		{Item: itemSonarQube, From: "26.6.0.123539-community", To: "26.12.0.136340-community"},
		{Item: itemScanner, From: "12.4", To: "12.5"},
		{Item: itemRust, From: "1.100.1", To: "1.100.2"},
	}
	changed, err := applyBumps(root, bumps)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Join(changed, ",") != "src/config.rs,docs/configuration.md,rust-toolchain.toml" {
		t.Errorf("changed = %v", changed)
	}
	if got := strings.Join(filesFor(bumps), ","); got != strings.Join(changed, ",") {
		t.Errorf("filesFor = %s, applyBumps changed %v", got, changed)
	}
	p, err := readPins(root)
	if err != nil {
		t.Fatal(err)
	}
	if p != candidatePins(Pins{SonarQube: "26.6.0.123539-community", Scanner: "12.4", Rust: "1.100.1", GoReleaser: "v2.19.0", Cosign: "v3.1.4"}, bumps) {
		t.Errorf("pins after apply = %+v", p)
	}
	doc, _ := readFile(root, configDoc)
	if strings.Contains(doc, "26.6.0") || strings.Contains(doc, "cli:12.4") || strings.Count(doc, "26.12.0.136340-community") != 2 {
		t.Errorf("doc not fully bumped:\n%s", doc)
	}
	rel, _ := readFile(root, releaseFile)
	if !strings.Contains(rel, "v2.19.0") || !strings.Contains(rel, "v3.1.4") {
		t.Error("the signing toolchain must never be edited")
	}
}

func TestApplyBumpsRefusesStalePinsAndSigning(t *testing.T) {
	root := fakeRepo(t)
	if _, err := applyBumps(root, []Bump{{Item: itemRust, From: "1.99.0", To: "1.99.1"}}); err == nil {
		t.Error("a bump whose From is not pinned must fail")
	}
	for _, item := range []string{itemGoReleaser, itemCosign, itemMCPServer} {
		if _, err := applyBumps(root, []Bump{{Item: item, From: "v1.0.0", To: "v1.0.1"}}); err == nil {
			t.Errorf("%s must never be bumped", item)
		}
	}
}
