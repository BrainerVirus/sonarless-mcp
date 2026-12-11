package main

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"reflect"
	"regexp"
	"sort"
	"strings"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/mcp/native"
)

// DriftReport is what `smoke --drift` writes and `publish --drift` reads: the
// tools/list of the latest sonarqube-mcp image for sonarless-mcp's default
// toolsets, captured live against the smoke instance's SonarQube.
type DriftReport struct {
	Image    string            `json:"image"`
	Digest   string            `json:"digest,omitempty"`
	Version  string            `json:"version,omitempty"` // serverInfo.version
	Toolsets string            `json:"toolsets"`          // SONARQUBE_TOOLSETS of the capture
	Tools    []json.RawMessage `json:"tools,omitempty"`
	// ToolToolset is the toolset of each tool tools.json lacks, found by
	// listing each toolset alone; a tool missing here was not found in any.
	ToolToolset map[string]string `json:"toolToolset,omitempty"`
	Note        string            `json:"note,omitempty"`    // a toolset lookup that failed
	Skipped     string            `json:"skipped,omitempty"` // why nothing was captured
	Error       string            `json:"error,omitempty"`
}

// toolChange is one tool whose definition differs.
type toolChange struct {
	Name    string
	Details []string
}

// toolDrift is the difference between tools.json and the upstream list.
type toolDrift struct {
	Added    []string
	Removed  []string
	Changed  []toolChange // input schema, annotations or other non-text fields
	TextOnly []toolChange // only titles and descriptions differ: low priority
}

func (d toolDrift) empty() bool {
	return len(d.Added)+len(d.Removed)+len(d.Changed)+len(d.TextOnly) == 0
}

// fingerprint identifies the difference itself, not the image it came from:
// a republished image with the same tools keeps it.
func (d toolDrift) fingerprint(toolsets map[string]string) string {
	h := sha256.New()
	for _, n := range d.Added {
		fmt.Fprintf(h, "+%s@%s\n", n, toolsets[n])
	}
	for _, n := range d.Removed {
		fmt.Fprintf(h, "-%s\n", n)
	}
	for _, group := range [][]toolChange{d.Changed, d.TextOnly} {
		for _, c := range group {
			fmt.Fprintf(h, "~%s:%s\n", c.Name, strings.Join(c.Details, ";"))
		}
		h.Write([]byte("|\n"))
	}
	return hex.EncodeToString(h.Sum(nil))[:16]
}

// toolMap decodes a tools/list array by name.
func toolMap(list []json.RawMessage) (map[string]map[string]any, error) {
	out := map[string]map[string]any{}
	for _, raw := range list {
		var t map[string]any
		if err := json.Unmarshal(raw, &t); err != nil {
			return nil, fmt.Errorf("decode a tool: %w", err)
		}
		name, _ := t["name"].(string)
		if name == "" {
			return nil, fmt.Errorf("a tool has no name: %.200s", raw)
		}
		out[name] = t
	}
	return out, nil
}

// addedTools lists the upstream tools base lacks, sorted.
func addedTools(base, upstream []json.RawMessage) ([]string, error) {
	d, err := diffTools(base, upstream)
	return d.Added, err
}

// diffTools compares two tools/list arrays, ignoring order. Pure.
func diffTools(base, upstream []json.RawMessage) (toolDrift, error) {
	var d toolDrift
	b, err := toolMap(base)
	if err != nil {
		return d, err
	}
	u, err := toolMap(upstream)
	if err != nil {
		return d, err
	}
	for name, ut := range u {
		bt, ok := b[name]
		if !ok {
			d.Added = append(d.Added, name)
			continue
		}
		if reflect.DeepEqual(bt, ut) {
			continue
		}
		c := toolChange{Name: name, Details: toolDetails(bt, ut)}
		if reflect.DeepEqual(stripText(bt, false), stripText(ut, false)) {
			d.TextOnly = append(d.TextOnly, c)
		} else {
			d.Changed = append(d.Changed, c)
		}
	}
	for name := range b {
		if _, ok := u[name]; !ok {
			d.Removed = append(d.Removed, name)
		}
	}
	sort.Strings(d.Added)
	sort.Strings(d.Removed)
	byName := func(cs []toolChange) { sort.Slice(cs, func(i, j int) bool { return cs[i].Name < cs[j].Name }) }
	byName(d.Changed)
	byName(d.TextOnly)
	return d, nil
}

// stripText drops every title and description, keeping property names: in a
// "properties" map the keys are parameter names, which may be "title".
func stripText(v any, inProperties bool) any {
	switch x := v.(type) {
	case map[string]any:
		out := map[string]any{}
		for k, val := range x {
			if !inProperties && (k == "title" || k == "description") {
				continue
			}
			out[k] = stripText(val, !inProperties && k == "properties")
		}
		return out
	case []any:
		out := make([]any, len(x))
		for i, val := range x {
			out[i] = stripText(val, false)
		}
		return out
	}
	return v
}

// toolDetails says what differs between two definitions of a tool.
func toolDetails(a, b map[string]any) []string {
	var out []string
	for _, k := range unionKeys(a, b) {
		av, aok := a[k]
		bv, bok := b[k]
		if reflect.DeepEqual(av, bv) {
			continue
		}
		switch {
		case !aok:
			out = append(out, fmt.Sprintf("`%s` added", k))
		case !bok:
			out = append(out, fmt.Sprintf("`%s` removed", k))
		case k == "inputSchema":
			am, _ := av.(map[string]any)
			bm, _ := bv.(map[string]any)
			for _, s := range schemaDetails(am, bm) {
				out = append(out, "input schema: "+s)
			}
		case k == "annotations":
			am, _ := av.(map[string]any)
			bm, _ := bv.(map[string]any)
			for _, h := range unionKeys(am, bm) {
				if !reflect.DeepEqual(am[h], bm[h]) {
					out = append(out, fmt.Sprintf("annotation `%s`: %s → %s", h, show(am, h), show(bm, h)))
				}
			}
		default:
			out = append(out, fmt.Sprintf("`%s` changed", k))
		}
	}
	return out
}

// schemaDetails names the changed parameters and required list of a schema.
func schemaDetails(a, b map[string]any) []string {
	var out []string
	ap, _ := a["properties"].(map[string]any)
	bp, _ := b["properties"].(map[string]any)
	for _, p := range unionKeys(ap, bp) {
		av, aok := ap[p]
		bv, bok := bp[p]
		switch {
		case !aok:
			out = append(out, fmt.Sprintf("parameter `%s` added", p))
		case !bok:
			out = append(out, fmt.Sprintf("parameter `%s` removed", p))
		case !reflect.DeepEqual(av, bv):
			what := "changed"
			if reflect.DeepEqual(stripText(av, false), stripText(bv, false)) {
				what = "description changed"
			}
			out = append(out, fmt.Sprintf("parameter `%s` %s", p, what))
		}
	}
	ar, br := stringSet(a["required"]), stringSet(b["required"])
	for _, p := range sortedKeys(br) {
		if !ar[p] {
			out = append(out, fmt.Sprintf("`%s` now required", p))
		}
	}
	for _, p := range sortedKeys(ar) {
		if !br[p] {
			out = append(out, fmt.Sprintf("`%s` no longer required", p))
		}
	}
	for _, k := range unionKeys(a, b) {
		if k != "properties" && k != "required" && !reflect.DeepEqual(a[k], b[k]) {
			out = append(out, fmt.Sprintf("`%s` changed", k))
		}
	}
	return out
}

func show(m map[string]any, k string) string {
	v, ok := m[k]
	if !ok {
		return "unset"
	}
	b, _ := json.Marshal(v)
	return "`" + string(b) + "`"
}

func unionKeys(a, b map[string]any) []string {
	set := map[string]bool{}
	for k := range a {
		set[k] = true
	}
	for k := range b {
		set[k] = true
	}
	return sortedKeys(set)
}

func sortedKeys(m map[string]bool) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func stringSet(v any) map[string]bool {
	out := map[string]bool{}
	list, _ := v.([]any)
	for _, x := range list {
		if s, ok := x.(string); ok {
			out[s] = true
		}
	}
	return out
}

// The drift issue: one at a time, found by its key marker, its body edited in
// place while the drift lasts.
var driftKey = key{"drift", "sonarqube-mcp-tools", "default-toolsets"}

const driftTitle = "sonarqube-mcp tools differ from the native engine's tools.json"

var reDriftFingerprint = regexp.MustCompile(`<!-- upstream-tool-drift fingerprint=([0-9a-f]+) -->`)

// nativeToolset reports whether the native engine has tools for toolset.
func nativeToolset(ts string) bool {
	return ts != "" && len(native.Unsupported(ts)) == 0
}

// renderDrift is the drift issue's body, without the key marker. It holds
// nothing run-specific, so a rerun on the same image renders the same text.
func renderDrift(d toolDrift, r DriftReport) string {
	var b strings.Builder
	fp := d.fingerprint(r.ToolToolset)
	fmt.Fprintf(&b, "The latest `%s` lists tools that differ from what the native MCP engine serves "+
		"(`internal/mcp/native/tools.json`, sonarqube-mcp %s). Found by the daily `upstream` workflow; "+
		"this issue is updated in place while the difference lasts and closes itself once tools.json matches again.\n\n",
		r.Image, native.UpstreamVersion)
	fmt.Fprintf(&b, "- Upstream image: `%s`", r.Image)
	if r.Digest != "" {
		fmt.Fprintf(&b, " (`%s`)", r.Digest)
	}
	b.WriteString("\n")
	if r.Version != "" {
		fmt.Fprintf(&b, "- Upstream server version: `%s`\n", r.Version)
	}
	fmt.Fprintf(&b, "- Toolsets compared: `%s` (sonarless-mcp's default `SONARLESS_MCP_TOOLSETS`)\n", r.Toolsets)

	if len(d.Added) > 0 {
		fmt.Fprintf(&b, "\n### Added tools (%d)\n\n| Tool | Toolset | Default (native) engine today |\n|---|---|---|\n", len(d.Added))
		for _, n := range d.Added {
			ts := r.ToolToolset[n]
			label, today := "unknown", "not served; `SONARLESS_MCP_ENGINE=java` serves it"
			if ts != "" {
				label = "`" + ts + "`"
				if !nativeToolset(ts) {
					today = "no native tools in this toolset: listing it in `SONARLESS_MCP_TOOLSETS` uses java"
				}
			}
			fmt.Fprintf(&b, "| `%s` | %s | %s |\n", n, label, today)
		}
		b.WriteString("\nA new tool in a toolset the native engine already serves is not served by default until it is " +
			"implemented in `internal/mcp/native`; the java engine serves it now.\n")
		if r.Note != "" {
			fmt.Fprintf(&b, "\nToolset lookup: %s\n", r.Note)
		}
	}
	if len(d.Removed) > 0 {
		fmt.Fprintf(&b, "\n### Removed tools (%d)\n\nUpstream no longer lists these; the native engine still serves them.\n\n", len(d.Removed))
		for _, n := range d.Removed {
			fmt.Fprintf(&b, "- `%s`\n", n)
		}
	}
	writeChanges := func(title, intro string, cs []toolChange) {
		if len(cs) == 0 {
			return
		}
		fmt.Fprintf(&b, "\n### %s (%d)\n\n%s", title, len(cs), intro)
		for _, c := range cs {
			fmt.Fprintf(&b, "- `%s`: %s\n", c.Name, strings.Join(c.Details, "; "))
		}
	}
	writeChanges("Changed tools", "Input schema, annotations or other fields differ: native callers may be validated or hinted differently.\n\n", d.Changed)
	writeChanges("Text-only changes (low priority)", "Only titles or descriptions differ.\n\n", d.TextOnly)

	b.WriteString("\n### To resolve\n\nImplement or adjust the tools in `internal/mcp/native` (and its toolset map), " +
		"re-capture `tools.json` from the upstream `tools/list` and bump `native.UpstreamVersion`. " +
		"See docs/automation.md.\n\n")
	fmt.Fprintf(&b, "<!-- upstream-tool-drift fingerprint=%s -->", fp)
	return b.String()
}

// driftFingerprint reads the fingerprint marker of an issue body.
func driftFingerprint(body string) string {
	if m := reDriftFingerprint.FindStringSubmatch(body); m != nil {
		return m[1]
	}
	return ""
}

// reportDrift keeps exactly one drift issue in step with the report:
//   - drift: create the issue, or edit the open one's body when it changed;
//     a closed one with the same difference stays closed (a human dismissed
//     it), a closed one with an older difference is reopened and updated.
//   - no drift: close the open one with a comment.
//   - no capture (smoke failed, no report): nothing.
//
// A failed capture is an error, so the run shows it.
func (g *github) reportDrift(all []issue, r *DriftReport, runURL string) error {
	switch {
	case r == nil:
		g.log("tool drift: no report; nothing to do")
		return nil
	case r.Skipped != "":
		g.log("tool drift: skipped (%s)", r.Skipped)
		return nil
	case r.Error != "":
		return fmt.Errorf("tool drift check failed: %s", r.Error)
	}
	d, err := diffTools(native.Tools(), r.Tools)
	if err != nil {
		return fmt.Errorf("tool drift: %w", err)
	}
	open := findIssue(all, driftKey, "open")
	if d.empty() {
		if open == nil {
			g.log("tool drift: none (%s matches tools.json)", r.Image)
			return nil
		}
		marker := "<!-- upstream:resolved run=" + markerValue.Replace(runURL) + " -->"
		if err := g.commentOnce(open.Number, fmt.Sprintf("tools.json matches the tools/list of `%s` (`%s`) again (%s). Closing.",
			r.Image, r.Digest, runURL), marker); err != nil {
			return err
		}
		_, err := g.write(g.issues, fmt.Sprintf("close #%d", open.Number), "",
			"issue", "close", fmt.Sprint(open.Number), "--reason", "completed")
		return err
	}

	body := renderDrift(d, *r)
	fp := driftFingerprint(body)
	full := body + "\n\n" + driftKey.marker() + "\n"
	if open == nil {
		closed := latestIssue(all, driftKey, "closed")
		if closed == nil {
			return g.createIssue(driftKey, driftTitle, body)
		}
		if driftFingerprint(closed.Body) == fp {
			g.log("tool drift: same difference as closed #%d; leaving it closed", closed.Number)
			return nil
		}
		if _, err := g.write(g.issues, fmt.Sprintf("reopen #%d", closed.Number), "",
			"issue", "reopen", fmt.Sprint(closed.Number)); err != nil {
			return err
		}
		open = closed
	} else if sameBody(open.Body, full) {
		g.log("tool drift: #%d is up to date", open.Number)
		return nil
	}
	_, err = g.write(g.issues, fmt.Sprintf("update #%d: %s", open.Number, driftTitle), full,
		"issue", "edit", fmt.Sprint(open.Number), "--title", driftTitle, "--body-file", "-")
	return err
}

// sameBody compares issue bodies as GitHub may store them (CRLF line ends).
func sameBody(a, b string) bool {
	norm := func(s string) string { return strings.TrimSpace(strings.ReplaceAll(s, "\r\n", "\n")) }
	return norm(a) == norm(b)
}

// latestIssue is the highest-numbered issue with key k in state.
func latestIssue(all []issue, k key, state string) *issue {
	var best *issue
	for i := range all {
		if all[i].key == k && all[i].State == state && (best == nil || all[i].Number > best.Number) {
			best = &all[i]
		}
	}
	return best
}

// driftToolsets is what the capture lists: what the java engine gets by
// default, so a toolset sonarless-mcp leaves out (dependency-risks) is no drift.
var driftToolsets = config.DefaultMCPToolsets
