package main

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
)

// Invented tools: none of these exist upstream.
const (
	fakeAlpha = `{"name":"alpha_tool","title":"Alpha","description":"Does alpha.","inputSchema":{"type":"object","properties":{"key":{"type":"string","description":"The key"},"title":{"type":"string","description":"A parameter named title"}},"required":["key"]},"annotations":{"readOnlyHint":true}}`
	fakeBeta  = `{"name":"beta_tool","title":"Beta","description":"Does beta.","inputSchema":{"type":"object","properties":{}},"annotations":{"readOnlyHint":true}}`
	fakeGamma = `{"name":"gamma_tool","title":"Gamma","description":"Does gamma.","inputSchema":{"type":"object","properties":{"page":{"type":"integer"}}},"annotations":{"readOnlyHint":true}}`
	fakeDelta = `{"name":"delta_tool","title":"Delta","description":"Does delta.","inputSchema":{"type":"object","properties":{"id":{"type":"string"}}},"annotations":{"readOnlyHint":false}}`
)

// repoNative is what the real repo's native engine serves, so its patterns
// stay in step with the Rust source.
var repoNative = sync.OnceValue(func() nativeEngine {
	n, err := readNative(filepath.Join("..", ".."))
	if err != nil {
		panic(err)
	}
	return n
})

func raws(ss ...string) []json.RawMessage {
	out := make([]json.RawMessage, len(ss))
	for i, s := range ss {
		out[i] = json.RawMessage(s)
	}
	return out
}

// editTool returns tool with fn applied to its decoded form.
func editTool(t *testing.T, tool string, fn func(m map[string]any)) string {
	t.Helper()
	var m map[string]any
	if err := json.Unmarshal([]byte(tool), &m); err != nil {
		t.Fatal(err)
	}
	fn(m)
	b, _ := json.Marshal(m)
	return string(b)
}

func schemaOf(m map[string]any) map[string]any { return m["inputSchema"].(map[string]any) }
func propsOf(m map[string]any) map[string]any  { return schemaOf(m)["properties"].(map[string]any) }

func TestDiffToolsSameListInAnotherOrderIsNoDrift(t *testing.T) {
	d, err := diffTools(raws(fakeAlpha, fakeBeta), raws(fakeBeta, fakeAlpha))
	if err != nil || !d.empty() {
		t.Fatalf("diff = %+v, %v", d, err)
	}
}

func TestDiffToolsClassifiesEveryKindOfChange(t *testing.T) {
	alpha := editTool(t, fakeAlpha, func(m map[string]any) { // schema: new required parameter
		propsOf(m)["branch"] = map[string]any{"type": "string"}
		schemaOf(m)["required"] = []any{"key", "branch"}
	})
	beta := editTool(t, fakeBeta, func(m map[string]any) { m["description"] = "Does beta better." })
	gamma := editTool(t, fakeGamma, func(m map[string]any) { // a parameter's description only
		propsOf(m)["page"].(map[string]any)["description"] = "Page number"
	})
	delta := editTool(t, fakeDelta, func(m map[string]any) { m["annotations"].(map[string]any)["readOnlyHint"] = true })
	d, err := diffTools(raws(fakeAlpha, fakeBeta, fakeGamma, fakeDelta),
		raws(delta, gamma, beta, alpha, `{"name":"omega_tool","inputSchema":{"type":"object"}}`))
	if err != nil {
		t.Fatal(err)
	}
	if strings.Join(d.Added, ",") != "omega_tool" || len(d.Removed) != 0 {
		t.Errorf("added %v removed %v", d.Added, d.Removed)
	}
	changed := map[string]string{}
	for _, c := range d.Changed {
		changed[c.Name] = strings.Join(c.Details, "; ")
	}
	text := map[string]string{}
	for _, c := range d.TextOnly {
		text[c.Name] = strings.Join(c.Details, "; ")
	}
	if got := changed["alpha_tool"]; !strings.Contains(got, "parameter `branch` added") || !strings.Contains(got, "`branch` now required") {
		t.Errorf("alpha_tool details %q", got)
	}
	if got := changed["delta_tool"]; got != "annotation `readOnlyHint`: `false` → `true`" {
		t.Errorf("delta_tool details %q", got)
	}
	if got := text["beta_tool"]; got != "`description` changed" {
		t.Errorf("beta_tool text-only details %q", got)
	}
	if got := text["gamma_tool"]; got != "input schema: parameter `page` description changed" {
		t.Errorf("gamma_tool text-only details %q", got)
	}
	if len(d.Changed) != 2 || len(d.TextOnly) != 2 {
		t.Errorf("changed %v text-only %v", d.Changed, d.TextOnly)
	}
}

func TestDiffToolsAParameterNamedTitleIsNotText(t *testing.T) {
	// Removing the parameter "title" is a schema change, not a text change.
	alpha := editTool(t, fakeAlpha, func(m map[string]any) { delete(propsOf(m), "title") })
	d, err := diffTools(raws(fakeAlpha), raws(alpha))
	if err != nil || len(d.Changed) != 1 || len(d.TextOnly) != 0 {
		t.Fatalf("diff = %+v, %v", d, err)
	}
	if got := d.Changed[0].Details; len(got) != 1 || got[0] != "input schema: parameter `title` removed" {
		t.Errorf("details %q", got)
	}
}

func TestDiffToolsRemovedAndBadInput(t *testing.T) {
	d, err := diffTools(raws(fakeAlpha, fakeBeta), raws(fakeAlpha))
	if err != nil || strings.Join(d.Removed, ",") != "beta_tool" {
		t.Errorf("diff = %+v, %v", d, err)
	}
	if _, err := diffTools(raws(fakeAlpha), raws(`{"title":"no name"}`)); err == nil {
		t.Error("a tool without a name must be an error")
	}
	if _, err := diffTools(raws(fakeAlpha), raws(`[`)); err == nil {
		t.Error("bad JSON must be an error")
	}
}

func TestRenderDrift(t *testing.T) {
	d, err := diffTools(raws(fakeAlpha, fakeBeta, fakeGamma),
		raws(fakeAlpha, editTool(t, fakeBeta, func(m map[string]any) { m["title"] = "Beta!" }), fakeDelta,
			`{"name":"omega_tool"}`, `{"name":"psi_tool"}`))
	if err != nil {
		t.Fatal(err)
	}
	r := DriftReport{Image: "sonarsource/sonarqube-mcp:latest", Digest: "sha256:0123abcd", Version: "9.9.0.1",
		Toolsets: "issues,projects", native: repoNative(), ToolToolset: map[string]string{"delta_tool": "issues", "omega_tool": "sources"}}
	body := renderDrift(d, r)
	for _, want := range []string{
		"`sonarsource/sonarqube-mcp:latest` (`sha256:0123abcd`)",
		"Upstream server version: `9.9.0.1`",
		"sonarqube-mcp " + repoNative().Version,
		"### Added tools (3)",
		"| `delta_tool` | `issues` | not served; `SONARLESS_MCP_ENGINE=java` serves it |",
		"| `omega_tool` | `sources` | no native tools in this toolset",
		"| `psi_tool` | unknown |",
		"### Removed tools (1)\n\nUpstream no longer lists these; the native engine still serves them.\n\n- `gamma_tool`",
		"### Text-only changes (low priority) (1)",
		"- `beta_tool`: `title` changed",
		"<!-- upstream-tool-drift fingerprint=",
	} {
		if !strings.Contains(body, want) {
			t.Errorf("body lacks %q:\n%s", want, body)
		}
	}
	if strings.Contains(body, "### Changed tools") {
		t.Error("no schema change, so no Changed section")
	}
	// Same difference from a republished image: same fingerprint.
	r2 := r
	r2.Digest, r2.Version = "sha256:ffff", "9.9.0.2"
	if a, b := driftFingerprint(body), driftFingerprint(renderDrift(d, r2)); a == "" || a != b {
		t.Errorf("fingerprints %q %q", a, b)
	}
	if renderDrift(d, r) != body {
		t.Error("rendering is not deterministic")
	}
}

// upstreamWith is the embedded tools.json plus invented tools, reversed, as
// a fresh upstream would list it.
func upstreamWith(extra ...string) []json.RawMessage {
	base := repoNative().Tools
	var out []json.RawMessage
	for i := len(base) - 1; i >= 0; i-- {
		out = append(out, base[i])
	}
	return append(out, raws(extra...)...)
}

func driftReport(extra ...string) *DriftReport {
	return &DriftReport{Image: "sonarsource/sonarqube-mcp:latest", Digest: "sha256:aaaa", Version: "9.9.0.1",
		Toolsets: repoNative().Toolsets, native: repoNative(), Tools: upstreamWith(extra...), ToolToolset: map[string]string{"omega_tool": "issues"}}
}

func driftIssues(f *fakeGH) []map[string]any {
	var out []map[string]any
	for _, is := range f.issues {
		if b, _ := is["body"].(string); strings.Contains(b, driftKey.marker()) {
			out = append(out, is)
		}
	}
	return out
}

func TestReportDriftOneIssueAcrossReruns(t *testing.T) {
	f := newFakeGH()
	g, _ := testGitHub(f)
	run := func(r *DriftReport, url string) {
		t.Helper()
		all, err := g.listIssues()
		if err != nil {
			t.Fatal(err)
		}
		if err := g.reportDrift(all, r, url); err != nil {
			t.Fatal(err)
		}
	}

	run(driftReport(`{"name":"omega_tool"}`), "run1")
	if f.count("gh issue create") != 1 || len(driftIssues(f)) != 1 {
		t.Fatalf("first drift: writes %v", f.writes)
	}
	body := driftIssues(f)[0]["body"].(string)
	if !strings.Contains(body, "`omega_tool` | `issues`") {
		t.Errorf("body:\n%s", body)
	}

	run(driftReport(`{"name":"omega_tool"}`), "run2")
	if len(f.writes) != 1 {
		t.Fatalf("a rerun with the same drift must change nothing: %v", f.writes)
	}

	run(driftReport(`{"name":"omega_tool"}`, `{"name":"psi_tool"}`), "run3")
	if f.count("gh issue edit 1") != 1 || f.count("gh issue create") != 1 {
		t.Fatalf("new drift must edit the open issue: %v", f.writes)
	}
	if b := driftIssues(f)[0]["body"].(string); !strings.Contains(b, "`psi_tool` | unknown") {
		t.Errorf("edited body:\n%s", b)
	}

	run(driftReport(), "run4") // tools.json matches again
	if f.count("gh issue comment 1") != 1 || f.count("gh issue close 1") != 1 || f.issue(1)["state"] != "closed" {
		t.Fatalf("no drift must close the issue: %v", f.writes)
	}
	run(driftReport(), "run5")
	if f.count("gh issue close") != 1 || f.count("gh issue comment") != 1 {
		t.Fatalf("no drift, nothing open: no writes expected: %v", f.writes)
	}

	run(driftReport(`{"name":"omega_tool"}`, `{"name":"psi_tool"}`), "run6") // the difference it closed with
	if f.count("gh issue reopen") != 0 || f.count("gh issue create") != 1 {
		t.Fatalf("the same difference must leave the closed issue closed: %v", f.writes)
	}

	run(driftReport(`{"name":"sigma_tool"}`), "run7") // a new difference
	if f.count("gh issue reopen 1") != 1 || f.count("gh issue edit 1") != 2 || f.count("gh issue create") != 1 {
		t.Fatalf("a new difference must reopen and update the one issue: %v", f.writes)
	}
	if len(driftIssues(f)) != 1 {
		t.Errorf("drift issues: %d", len(driftIssues(f)))
	}
}

func TestReportDriftNothingToReport(t *testing.T) {
	for name, r := range map[string]*DriftReport{
		"nil":     nil,
		"skipped": {Skipped: "the smoke test did not pass"},
	} {
		f := newFakeGH()
		g, _ := testGitHub(f)
		if err := g.reportDrift(nil, r, "run"); err != nil || len(f.writes) != 0 {
			t.Errorf("%s: err %v writes %v", name, err, f.writes)
		}
	}
	f := newFakeGH()
	g, _ := testGitHub(f)
	if err := g.reportDrift(nil, &DriftReport{Error: "pull failed"}, "run"); err == nil || len(f.writes) != 0 {
		t.Errorf("a failed capture must be an error and write nothing: %v %v", err, f.writes)
	}
}

func TestReportDriftDryRunWritesNothing(t *testing.T) {
	f := newFakeGH()
	g, _ := testGitHub(f)
	g.dryRun = true
	if err := g.reportDrift(nil, driftReport(`{"name":"omega_tool"}`), "run"); err != nil || len(f.writes) != 0 {
		t.Errorf("dry run: %v %v", err, f.writes)
	}
}

func TestPublishReportsDriftWhenTheSmokeFails(t *testing.T) {
	f := newFakeGH()
	g, git := testGitHub(f)
	fail := SmokeResult{Error: "boom", SonarQube: "1", Scanner: "2", MCPImage: "3"}
	if err := publish(g, git, Plan{}, fail, driftReport(`{"name":"omega_tool"}`), "run"); err != nil {
		t.Fatal(err)
	}
	if len(driftIssues(f)) != 1 {
		t.Errorf("drift issue not opened: %v", f.writes)
	}
}

func TestAttributeToolsets(t *testing.T) {
	lists := map[string][]json.RawMessage{
		"projects": raws(`{"name":"proj_a"}`, `{"name":"proj_new"}`),
		"issues":   raws(`{"name":"proj_a"}`, `{"name":"proj_new"}`, `{"name":"iss_new"}`),
		"rules":    raws(`{"name":"proj_a"}`, `{"name":"proj_new"}`, `{"name":"rule_new"}`),
		"coverage": raws(`{"name":"proj_a"}`, `{"name":"proj_new"}`),
	}
	var asked []string
	list := func(_ context.Context, ts string) (string, []json.RawMessage, error) {
		asked = append(asked, ts)
		return "v", lists[ts], nil
	}
	got, err := attributeToolsets(context.Background(), []string{"iss_new", "proj_new", "rule_new", "lost_new"},
		[]string{"coverage", "issues", "projects", "rules"}, list)
	if err != nil {
		t.Fatal(err)
	}
	want := map[string]string{"iss_new": "issues", "proj_new": "projects", "rule_new": "rules"}
	if fmt.Sprint(got) != fmt.Sprint(want) {
		t.Errorf("got %v, want %v", got, want)
	}
	if strings.Join(asked, ",") != "projects,coverage,issues,rules" {
		t.Errorf("listed %v", asked)
	}

	// Stops once every tool is found.
	asked = nil
	if _, err := attributeToolsets(context.Background(), []string{"iss_new"}, []string{"issues", "rules"}, list); err != nil {
		t.Fatal(err)
	}
	if strings.Join(asked, ",") != "projects,issues" {
		t.Errorf("listed %v", asked)
	}
}

func TestPickDigest(t *testing.T) {
	out := "other/image@sha256:1111\nsonarsource/sonarqube-mcp@sha256:2222\n"
	if got := pickDigest("sonarsource/sonarqube-mcp:latest", out); got != "sha256:2222" {
		t.Errorf("got %q", got)
	}
	if got := pickDigest("localhost:5000/sonarqube-mcp", "localhost:5000/sonarqube-mcp@sha256:3333"); got != "sha256:3333" {
		t.Errorf("registry with a port: %q", got)
	}
}

func TestDriftContainerJoinsTheSmokeInstance(t *testing.T) {
	cfg, err := readFile(filepath.Join("..", ".."), configFile)
	if err != nil {
		t.Fatal(err)
	}
	// driftNetwork and driftSonarURL spell out what these make of the instance.
	for _, name := range []string{
		"pub fn network(&self) -> &str {\n        self.get(INSTANCE)\n",
		`format!("{}-server", self.get(INSTANCE))`,
		`format!("http://{}:9000", self.server_container())`,
	} {
		if !strings.Contains(cfg, name) {
			t.Errorf("%s no longer has %q: drift uses %s %s", configFile, name, driftNetwork, driftSonarURL)
		}
	}
	if !ownedBy(smokeInstance, driftContainer) {
		t.Error("cleanupInstance must match the drift container")
	}
	args := strings.Join(driftRunArgs("img:1", 19236, "issues,projects"), " ")
	for _, want := range []string{"--name upstream-smoke-drift", "--network upstream-smoke", "-p 127.0.0.1:19236:8080",
		"SONARQUBE_TRANSPORT=http", "SONARQUBE_URL=http://upstream-smoke-server:9000", "SONARQUBE_TOOLSETS=issues,projects"} {
		if !strings.Contains(args, want) {
			t.Errorf("run args lack %q: %s", want, args)
		}
	}
	if !strings.HasSuffix(args, " img:1") {
		t.Errorf("image must come last: %s", args)
	}
}

// fakeDocker records docker commands and remembers the toolsets of the last
// started container for fakeMCP.
type fakeDocker struct {
	mu       sync.Mutex
	cmds     []string
	toolsets string
	failPull bool
	starting atomic.Int32 // how many initialize calls come before the server is up
}

func (d *fakeDocker) run(_ string, name string, args ...string) (string, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.cmds = append(d.cmds, strings.Join(args, " "))
	switch {
	case name != "docker":
		return "", fmt.Errorf("unexpected %s", name)
	case args[0] == "pull" && d.failPull:
		return "", fmt.Errorf("docker pull: denied")
	case args[0] == "image":
		return "sonarsource/sonarqube-mcp@sha256:feed\n", nil
	case args[0] == "run":
		d.toolsets = ""
		for _, a := range args {
			if v, ok := strings.CutPrefix(a, "SONARQUBE_TOOLSETS="); ok {
				d.toolsets = v
			}
		}
	}
	return "", nil
}

func (d *fakeDocker) current() string {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.toolsets
}

// fakeMCP is an upstream server over Streamable HTTP: event-stream answers,
// a session id, and tools/list in pages of two.
func fakeMCP(t *testing.T, d *fakeDocker, tools map[string][]json.RawMessage) *httptest.Server {
	return httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/health" {
			return
		}
		if r.Header.Get("Authorization") != "Bearer invented-token" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		var m struct {
			ID     *int   `json:"id"`
			Method string `json:"method"`
			Params struct {
				Cursor string `json:"cursor"`
			} `json:"params"`
		}
		_ = json.NewDecoder(r.Body).Decode(&m)
		if m.Method == "initialize" {
			if d.starting.Add(-1) >= 0 {
				w.WriteHeader(http.StatusInternalServerError)
				fmt.Fprint(w, `{"jsonRpcError":{"code":-32603,"message":"Cannot invoke \"io.modelcontextprotocol.server.McpStatelessServerHandler.handleRequest(x)\" because \"this.mcpHandler\" is null"}}`)
				return
			}
			w.Header().Set("Mcp-Session-Id", "s1")
		} else if r.Header.Get("Mcp-Session-Id") != "s1" {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		if m.ID == nil {
			w.WriteHeader(http.StatusAccepted)
			return
		}
		var result any
		switch m.Method {
		case "initialize":
			result = map[string]any{"serverInfo": map[string]any{"name": "sonarqube-mcp-server", "version": "9.9.0.1"}}
		case "tools/list":
			all := tools[d.current()]
			start, _ := strconv.Atoi(m.Params.Cursor)
			end := min(start+2, len(all))
			page := map[string]any{"tools": all[start:end]}
			if end < len(all) {
				page["nextCursor"] = strconv.Itoa(end)
			}
			result = page
		}
		b, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "id": *m.ID, "result": result})
		w.Header().Set("Content-Type", "text/event-stream")
		fmt.Fprintf(w, "event: message\ndata: %s\n\n", b)
	}))
}

func TestCaptureDrift(t *testing.T) {
	home := t.TempDir()
	if err := os.WriteFile(filepath.Join(home, "token"), []byte("invented-token\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	d := &fakeDocker{}
	d.starting.Store(2)
	srv := fakeMCP(t, d, map[string][]json.RawMessage{
		repoNative().Toolsets: upstreamWith(`{"name":"omega_tool"}`),
		"projects":            raws(`{"name":"search_my_sonarqube_projects"}`),
		"coverage":            raws(`{"name":"search_my_sonarqube_projects"}`),
		"duplications":        raws(`{"name":"search_my_sonarqube_projects"}`, `{"name":"omega_tool"}`),
	})
	defer srv.Close()
	r := captureDrift(context.Background(), driftOptions{Native: repoNative(), Home: home, Port: 19236, Image: "sonarsource/sonarqube-mcp:latest",
		Log: &strings.Builder{}, Docker: d, BaseURL: srv.URL})
	if r.Error != "" {
		t.Fatal(r.Error)
	}
	if r.Version != "9.9.0.1" || r.Digest != "sha256:feed" || len(r.Tools) != len(repoNative().Tools)+1 {
		t.Errorf("report %s %s %d tools", r.Version, r.Digest, len(r.Tools))
	}
	if fmt.Sprint(r.ToolToolset) != "map[omega_tool:duplications]" {
		t.Errorf("toolsets %v", r.ToolToolset)
	}
	if last := d.cmds[len(d.cmds)-1]; last != "rm -f "+driftContainer {
		t.Errorf("the capture container must be removed last: %v", d.cmds)
	}
	runs := 0
	for _, c := range d.cmds {
		if strings.HasPrefix(c, "run ") {
			runs++
		}
	}
	if runs != 4 { // the default toolsets, projects, coverage, duplications
		t.Errorf("container starts %d: %v", runs, d.cmds)
	}
}

func TestCaptureDriftFailures(t *testing.T) {
	r := captureDrift(context.Background(), driftOptions{Home: t.TempDir(), Image: "img", Log: &strings.Builder{}, Docker: &fakeDocker{}})
	if !strings.Contains(r.Error, "no SonarQube token") {
		t.Errorf("no token: %q", r.Error)
	}
	home := t.TempDir()
	_ = os.WriteFile(filepath.Join(home, "token"), []byte("invented-token"), 0o600)
	r = captureDrift(context.Background(), driftOptions{Home: home, Image: "img", Log: &strings.Builder{}, Docker: &fakeDocker{failPull: true}})
	if !strings.Contains(r.Error, "denied") {
		t.Errorf("pull failure: %q", r.Error)
	}
}

func TestListToolsHTTPPlainJSON(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var m struct {
			ID     *int   `json:"id"`
			Method string `json:"method"`
		}
		_ = json.NewDecoder(r.Body).Decode(&m)
		if m.ID == nil {
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch m.Method {
		case "initialize":
			fmt.Fprintf(w, `{"jsonrpc":"2.0","id":%d,"result":{"serverInfo":{"version":"1.0"}}}`, *m.ID)
		default:
			fmt.Fprintf(w, `{"jsonrpc":"2.0","id":%d,"error":{"code":-32601,"message":"nope"}}`, *m.ID)
		}
	}))
	defer srv.Close()
	if _, _, err := listToolsHTTP(context.Background(), srv.URL, "t"); err == nil || !strings.Contains(err.Error(), "nope") {
		t.Errorf("err %v", err)
	}
}
