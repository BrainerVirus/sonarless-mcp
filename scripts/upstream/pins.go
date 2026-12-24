package main

import (
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

// Files the pins live in, relative to the repo root.
var (
	configFile    = filepath.Join("src", "config.rs")
	configDoc     = filepath.Join("docs", "configuration.md")
	toolchainFile = "rust-toolchain.toml"
	releaseFile   = filepath.Join(".github", "workflows", "release.yml")
)

const scannerRepo = "sonarsource/sonar-scanner-cli"

// Pins are the upstream versions the repo pins today.
type Pins struct {
	SonarQube  string `json:"sonarqube"`  // image tag, 26.6.0.123539-community
	Scanner    string `json:"scanner"`    // image tag, 12.4
	Rust       string `json:"rust"`       // rust-toolchain.toml channel, 1.100.1
	GoReleaser string `json:"goreleaser"` // release.yml, v2.19.0
	Cosign     string `json:"cosign"`     // release.yml, v3.1.4
}

// ScannerImage is the full scanner image reference.
func (p Pins) ScannerImage() string { return scannerRepo + ":" + p.Scanner }

var (
	reSonarQube  = regexp.MustCompile(`\bkey\(\s*SONARQUBE_VERSION,\s*"([^"]+)"`)
	reScanner    = regexp.MustCompile(`\bproject_key\(\s*SCANNER_IMAGE,\s*"` + regexp.QuoteMeta(scannerRepo) + `:([^"]+)"`)
	reChannel    = regexp.MustCompile(`(?m)^channel = "([^"]+)"`)
	reGoReleaser = regexp.MustCompile(`(?m)^\s+version: (v\S+)`)
	reCosign     = regexp.MustCompile(`(?m)^\s+cosign-release: (v\S+)`)
)

func readFile(root, rel string) (string, error) {
	b, err := os.ReadFile(filepath.Join(root, rel))
	return string(b), err
}

func find(re *regexp.Regexp, text, what, file string) (string, error) {
	m := re.FindStringSubmatch(text)
	if m == nil {
		return "", fmt.Errorf("%s: cannot find the %s pin", file, what)
	}
	return m[1], nil
}

// readPins reads the current pins from the repo at root.
func readPins(root string) (Pins, error) {
	var p Pins
	cfg, err := readFile(root, configFile)
	if err != nil {
		return p, err
	}
	if p.SonarQube, err = find(reSonarQube, cfg, "SonarQube image", configFile); err != nil {
		return p, err
	}
	if p.Scanner, err = find(reScanner, cfg, "scanner image", configFile); err != nil {
		return p, err
	}
	toolchain, err := readFile(root, toolchainFile)
	if err != nil {
		return p, err
	}
	if p.Rust, err = find(reChannel, toolchain, "Rust channel", toolchainFile); err != nil {
		return p, err
	}
	rel, err := readFile(root, releaseFile)
	if err != nil {
		return p, err
	}
	if p.GoReleaser, err = find(reGoReleaser, rel, "GoReleaser version", releaseFile); err != nil {
		return p, err
	}
	if p.Cosign, err = find(reCosign, rel, "cosign-release", releaseFile); err != nil {
		return p, err
	}
	return p, nil
}

// edit is one exact text replacement in one file.
type edit struct {
	file, old, new string
}

// bumpEdits lists the edits that apply b. Only the SonarQube image, the
// scanner image and the Rust channel are ever bumped.
func bumpEdits(b Bump) ([]edit, error) {
	switch b.Item {
	case itemSonarQube:
		return []edit{
			{configFile, `"` + b.From + `"`, `"` + b.To + `"`},
			{configDoc, b.From, b.To},
		}, nil
	case itemScanner:
		from, to := scannerRepo+":"+b.From, scannerRepo+":"+b.To
		return []edit{{configFile, from, to}, {configDoc, from, to}}, nil
	case itemRust:
		return []edit{{toolchainFile, `channel = "` + b.From + `"`, `channel = "` + b.To + `"`}}, nil
	}
	return nil, fmt.Errorf("%s is never bumped automatically", b.Item)
}

// applyBumps edits the files under root and returns the changed paths (sorted
// by first change). Every edit must match: a pin that moved without the
// pipeline knowing is an error, not a silent no-op.
func applyBumps(root string, bumps []Bump) ([]string, error) {
	var changed []string
	seen := map[string]bool{}
	for _, b := range bumps {
		edits, err := bumpEdits(b)
		if err != nil {
			return changed, err
		}
		for _, e := range edits {
			text, err := readFile(root, e.file)
			if err != nil {
				return changed, err
			}
			if !strings.Contains(text, e.old) {
				return changed, fmt.Errorf("%s: %q not found for the %s bump", e.file, e.old, b.Item)
			}
			text = strings.ReplaceAll(text, e.old, e.new)
			if err := os.WriteFile(filepath.Join(root, e.file), []byte(text), 0o644); err != nil {
				return changed, err
			}
			if !seen[e.file] {
				seen[e.file] = true
				changed = append(changed, filepath.ToSlash(e.file))
			}
		}
	}
	return changed, nil
}

// filesFor lists the files the bumps would change, without touching them.
func filesFor(bumps []Bump) []string {
	var out []string
	seen := map[string]bool{}
	for _, b := range bumps {
		edits, _ := bumpEdits(b)
		for _, e := range edits {
			if f := filepath.ToSlash(e.file); !seen[f] {
				seen[f] = true
				out = append(out, f)
			}
		}
	}
	return out
}

// candidatePins is cur with the bumps applied.
func candidatePins(cur Pins, bumps []Bump) Pins {
	for _, b := range bumps {
		switch b.Item {
		case itemSonarQube:
			cur.SonarQube = b.To
		case itemScanner:
			cur.Scanner = b.To
		case itemRust:
			cur.Rust = b.To
		}
	}
	return cur
}

// commitSubject is the squash subject of the deps/upstream PR. commitlint
// caps the header at 100 characters and the squash merge appends " (#NNNN)".
func commitSubject(bumps []Bump) string {
	var parts []string
	for _, b := range bumps {
		to := b.To
		if v, ok := parseVersion(to); ok && b.Item == itemSonarQube {
			to = v.short()
		}
		parts = append(parts, b.Item+" "+to)
	}
	s := "fix(deps): bump " + strings.Join(parts, ", ")
	if len(s) > 90 {
		s = fmt.Sprintf("fix(deps): bump %d upstream pins", len(bumps))
	}
	return s
}
