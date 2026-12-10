package mcp

import (
	"context"
	"encoding/json"
	"fmt"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/idle"
)

// Agents that start a scan and query its project in the same turn (parallel
// tool calls) read the previous analysis, then poll until it changes. A call
// to the local server about a project being scanned waits for that scan
// instead, up to scanWait: under the 60s tool timeout some clients have.
var (
	scanWait = 45 * time.Second
	scanPoll = time.Second
	// runningScans lists the scans running on this machine (a variable so
	// tests can fake them).
	runningScans = func(cfg *config.Config) []idle.Proc { return idle.Running(cfg, idle.KindScan) }
)

// waitForScan waits while a scan of a project the call is about runs, and
// returns a note for the answer when it is still running after scanWait.
func (s *Shim) waitForScan(ctx context.Context, params json.RawMessage) string {
	if s.Cfg == nil {
		return ""
	}
	keys := callProjects(params)
	if len(keys) == 0 && s.Project != nil {
		keys = map[string]bool{s.Project.Key: true}
	}
	scanning := func() *idle.Proc {
		for _, p := range runningScans(s.Cfg) {
			if keys[p.Project] {
				return &p
			}
		}
		return nil
	}
	scan := scanning()
	if scan == nil {
		return ""
	}
	deadline := time.Now().Add(scanWait)
	for scan != nil && time.Now().Before(deadline) {
		select {
		case <-ctx.Done():
			return ""
		case <-time.After(scanPoll):
		}
		scan = scanning()
	}
	if scan == nil {
		return ""
	}
	return fmt.Sprintf("sonarless-mcp: a scan of %q (started %s ago) is still running, so this answer is from the "+
		"previous analysis. The scan returns only once its results are in: wait for it to return, then ask "+
		"again, instead of polling.", scan.Project, time.Since(scan.Started).Round(time.Second))
}

// callProjects returns the project keys a tools/call names.
func callProjects(params json.RawMessage) map[string]bool {
	var p struct {
		Arguments map[string]any `json:"arguments"`
	}
	_ = json.Unmarshal(params, &p)
	out := map[string]bool{}
	for _, k := range []string{"projectKey", "projectKeys", "projects", "component"} {
		switch v := p.Arguments[k].(type) {
		case string:
			if v != "" {
				out[v] = true
			}
		case []any:
			for _, x := range v {
				if s, ok := x.(string); ok && s != "" {
					out[s] = true
				}
			}
		}
	}
	return out
}

// appendResultText adds a text item to a tools/call result's content.
func appendResultText(result json.RawMessage, text string) json.RawMessage {
	var r map[string]any
	if json.Unmarshal(result, &r) != nil {
		return result
	}
	content, _ := r["content"].([]any)
	r["content"] = append(content, map[string]any{"type": "text", "text": text})
	b, err := json.Marshal(r)
	if err != nil {
		return result
	}
	return b
}
