package scan

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// tailLines is how much of the scanner log a failed scan shows.
const tailLines = 40

// LogPath is where the full output of the last scan of key is saved.
func LogPath(cfg *config.Config, key string) string {
	safe := strings.Map(func(r rune) rune {
		if r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || r == '.' || r == '-' || r == '_' {
			return r
		}
		return '_'
	}, key)
	return filepath.Join(cfg.CacheDir, "scans", safe+".log")
}

// openLog truncates and opens the scan log of key. It names the workspace
// and the build's output, so it is readable by the user only.
func openLog(cfg *config.Config, key string) (*os.File, error) {
	p := LogPath(cfg, key)
	if err := os.MkdirAll(filepath.Dir(p), 0o700); err != nil {
		return nil, err
	}
	return os.OpenFile(p, os.O_CREATE|os.O_TRUNC|os.O_WRONLY, 0o600)
}

// logTail returns the last n lines of the file at p.
func logTail(p string, n int) string {
	b, err := os.ReadFile(p)
	if err != nil {
		return ""
	}
	lines := strings.Split(strings.TrimRight(strings.ReplaceAll(string(b), "\r\n", "\n"), "\n"), "\n")
	if len(lines) > n {
		lines = lines[len(lines)-n:]
	}
	return strings.Join(lines, "\n")
}

func indent(s string) string {
	if s == "" {
		return "  (the log is empty)"
	}
	return "  " + strings.ReplaceAll(s, "\n", "\n  ")
}

// summaryMetrics are the measures the scan summary shows, in order, with
// their labels and units.
var summaryMetrics = []struct{ key, label, unit string }{
	{"new_violations", "new issues", ""},
	{"violations", "issues", ""},
	{"bugs", "bugs", ""},
	{"vulnerabilities", "vulnerabilities", ""},
	{"code_smells", "code smells", ""},
	{"security_hotspots", "hotspots", ""},
	{"coverage", "coverage", "%"},
	{"duplicated_lines_density", "duplications", "%"},
}

// summarizeMeasures returns one line of the project's key metrics, or ""
// when the server would not say.
func summarizeMeasures(ctx context.Context, admin *sonar.Client, key string) string {
	keys := make([]string, len(summaryMetrics))
	for i, m := range summaryMetrics {
		keys[i] = m.key
	}
	raw, err := admin.Measures(ctx, key, keys)
	if err != nil {
		return ""
	}
	var r struct {
		Component struct {
			Measures []struct {
				Metric string `json:"metric"`
				Value  string `json:"value"`
				Period *struct {
					Value string `json:"value"`
				} `json:"period"`
			} `json:"measures"`
		} `json:"component"`
	}
	if json.Unmarshal(raw, &r) != nil {
		return ""
	}
	got := map[string]string{}
	for _, m := range r.Component.Measures {
		v := m.Value
		if v == "" && m.Period != nil { // new-code metrics carry their value in the period
			v = m.Period.Value
		}
		if v != "" {
			got[m.Metric] = v
		}
	}
	var parts []string
	for _, m := range summaryMetrics {
		if v, ok := got[m.key]; ok {
			parts = append(parts, fmt.Sprintf("%s %s%s", m.label, v, m.unit))
		}
	}
	if len(parts) == 0 {
		return ""
	}
	return "metrics:   " + strings.Join(parts, ", ")
}
