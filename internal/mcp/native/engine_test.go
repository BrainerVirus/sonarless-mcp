package native

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"reflect"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
)

// fakeSonar answers each Web API path with a canned body and records the
// requests (path, decoded query or form, bearer token).
type fakeSonar struct {
	mu       sync.Mutex
	requests []string
	answers  map[string]answer // by path
}

type answer struct {
	status int
	body   string
}

func (f *fakeSonar) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	params := r.URL.RawQuery
	if r.Method == http.MethodPost {
		b, _ := io.ReadAll(r.Body)
		params = string(b)
	}
	f.mu.Lock()
	f.requests = append(f.requests, r.Method+" "+r.URL.Path+" "+decode(params)+" "+r.Header.Get("Authorization"))
	f.mu.Unlock()
	a, ok := f.answers[r.URL.Path]
	if !ok {
		w.WriteHeader(http.StatusNotFound)
		return
	}
	if a.status != 0 {
		w.WriteHeader(a.status)
	}
	_, _ = io.WriteString(w, a.body)
}

// decode makes a query readable for assertions: "p=1&ps=500".
func decode(q string) string {
	parts := strings.Split(q, "&")
	for i, p := range parts {
		if s, err := url.QueryUnescape(p); err == nil {
			parts[i] = s
		}
	}
	return strings.Join(parts, "&")
}

func newEngine(t *testing.T, answers map[string]answer) (*Engine, *fakeSonar, string) {
	t.Helper()
	f := &fakeSonar{answers: answers}
	srv := httptest.NewServer(f)
	t.Cleanup(srv.Close)
	return &Engine{BaseURL: srv.URL, Version: "test"}, f, srv.URL
}

// rpc posts one JSON-RPC request to the engine as the shim does.
func rpc(t *testing.T, e *Engine, method string, params any) (int, message) {
	t.Helper()
	p, _ := json.Marshal(params)
	body, _ := json.Marshal(message{JSONRPC: "2.0", ID: json.RawMessage("7"), Method: method, Params: p})
	req := httptest.NewRequest(http.MethodPost, "/mcp", bytes.NewReader(body))
	req.Header.Set("Authorization", "Bearer tok")
	rec := httptest.NewRecorder()
	e.ServeHTTP(rec, req)
	var m message
	if rec.Code == http.StatusOK {
		if err := json.Unmarshal(rec.Body.Bytes(), &m); err != nil {
			t.Fatalf("reply %q: %v", rec.Body.String(), err)
		}
	}
	return rec.Code, m
}

type result struct {
	Content []struct {
		Type string `json:"type"`
		Text string `json:"text"`
	} `json:"content"`
	IsError bool `json:"isError"`
}

func call(t *testing.T, e *Engine, tool string, a map[string]any) result {
	t.Helper()
	code, m := rpc(t, e, "tools/call", map[string]any{"name": tool, "arguments": a})
	if code != http.StatusOK || m.Error != nil {
		t.Fatalf("%s: HTTP %d, error %+v", tool, code, m.Error)
	}
	var r result
	if err := json.Unmarshal(m.Result, &r); err != nil || len(r.Content) != 1 || r.Content[0].Type != "text" {
		t.Fatalf("%s: result %s", tool, m.Result)
	}
	return r
}

func TestToolsListIsTheUpstreamFixtureVerbatim(t *testing.T) {
	e, _, _ := newEngine(t, nil)
	_, m := rpc(t, e, "tools/list", map[string]any{})
	var got struct {
		Tools []json.RawMessage `json:"tools"`
	}
	if err := json.Unmarshal(m.Result, &got); err != nil {
		t.Fatal(err)
	}
	var want []json.RawMessage
	if err := json.Unmarshal(toolsJSON, &want); err != nil {
		t.Fatal(err)
	}
	if len(got.Tools) != 17 || len(want) != 17 {
		t.Fatalf("tools: served %d, fixture %d; want 17", len(got.Tools), len(want))
	}
	for i := range want {
		var a, b any
		_ = json.Unmarshal(got.Tools[i], &a)
		_ = json.Unmarshal(want[i], &b)
		if !reflect.DeepEqual(a, b) {
			t.Errorf("tool %d differs from the fixture:\n got %s\nwant %s", i, got.Tools[i], want[i])
		}
	}
	// Every served tool has an implementation and a toolset, and back.
	names := map[string]bool{}
	for _, raw := range want {
		var n struct{ Name string }
		_ = json.Unmarshal(raw, &n)
		names[n.Name] = true
		if handlers[n.Name] == nil || toolsets[n.Name] == "" {
			t.Errorf("%s: no handler or toolset", n.Name)
		}
	}
	for n := range handlers {
		if !names[n] {
			t.Errorf("handler %s is not in tools.json", n)
		}
	}
}

// The default engine is native only for the toolsets config.NativeToolsets
// lists, so that list must be exactly the toolsets this engine serves.
func TestConfigNativeToolsetsMatchTheEngine(t *testing.T) {
	served := map[string]bool{}
	for _, ts := range toolsets {
		served[ts] = true
	}
	var got []string
	for ts := range served {
		got = append(got, ts)
	}
	sort.Strings(got)
	want := slices.Clone(config.NativeToolsets)
	sort.Strings(want)
	if !slices.Equal(got, want) {
		t.Errorf("the engine serves %v; config.NativeToolsets is %v", got, want)
	}
	if un := Unsupported(strings.Join(config.NativeToolsets, ",")); len(un) != 0 {
		t.Errorf("Unsupported(NativeToolsets) = %v", un)
	}
}

func toolNames(t *testing.T, e *Engine) []string {
	t.Helper()
	_, m := rpc(t, e, "tools/list", map[string]any{})
	var got struct{ Tools []struct{ Name string } }
	_ = json.Unmarshal(m.Result, &got)
	var out []string
	for _, x := range got.Tools {
		out = append(out, x.Name)
	}
	sort.Strings(out)
	return out
}

func TestToolsetsAndReadOnlyFilterTheList(t *testing.T) {
	e := &Engine{Toolsets: "rules,quality-gates"}
	want := []string{"get_project_quality_gate_status", "list_branches", "list_pull_requests", "list_quality_gates",
		"search_my_sonarqube_projects", "show_rule"} // projects is always on, like upstream
	if got := toolNames(t, e); !reflect.DeepEqual(got, want) {
		t.Errorf("toolsets rules,quality-gates: %v, want %v", got, want)
	}
	ro := toolNames(t, &Engine{Toolsets: "default", ReadOnly: true})
	if len(ro) != 15 || strings.Contains(strings.Join(ro, " "), "change_") {
		t.Errorf("read-only kept %v", ro)
	}
	// A tool not served is not callable either.
	code, m := rpc(t, e, "tools/call", map[string]any{"name": "show_security_hotspot", "arguments": map[string]any{"hotspotKey": "h"}})
	if code != http.StatusOK || m.Error == nil || m.Error.Code != -32601 || m.Error.Message != "Tool not found: show_security_hotspot" {
		t.Errorf("filtered tool: HTTP %d %+v", code, m.Error)
	}
	if un := Unsupported("issues,dependency-risks, sources"); !reflect.DeepEqual(un, []string{"dependency-risks", "sources"}) {
		t.Errorf("Unsupported = %v", un)
	}
}

func TestInitializeAndNotifications(t *testing.T) {
	e, _, _ := newEngine(t, nil)
	_, m := rpc(t, e, "initialize", map[string]any{"protocolVersion": "2025-03-26"})
	var r struct {
		ProtocolVersion string
		ServerInfo      struct{ Name, Version string }
		Instructions    string
	}
	_ = json.Unmarshal(m.Result, &r)
	if r.ProtocolVersion != "2025-03-26" || r.ServerInfo.Name != "sonarqube-mcp-server" ||
		r.ServerInfo.Version != UpstreamVersion+"+sonarless.test" || !strings.HasPrefix(r.Instructions, "Transform your code quality workflow") {
		t.Errorf("initialize = %s", m.Result)
	}
	body := `{"jsonrpc":"2.0","method":"notifications/initialized"}`
	rec := httptest.NewRecorder()
	e.ServeHTTP(rec, httptest.NewRequest(http.MethodPost, "/mcp", strings.NewReader(body)))
	if rec.Code != http.StatusAccepted {
		t.Errorf("notification: HTTP %d", rec.Code)
	}
	if _, m := rpc(t, e, "resources/list", nil); m.Error == nil || m.Error.Code != -32601 {
		t.Errorf("unknown method: %+v", m.Error)
	}
}

// Each row calls one tool against canned SonarQube answers and checks the
// Web API requests and the exact text upstream would produce.
func TestTools(t *testing.T) {
	issues := `{"paging":{"pageIndex":1,"pageSize":100,"total":1},"issues":[{"key":"I1","rule":"py:S1","project":"p","component":"p:a.py",
		"severity":"MAJOR","status":"OPEN","message":"Fix <this> & that","cleanCodeAttribute":"CLEAR","cleanCodeAttributeCategory":"INTENTIONAL",
		"author":"","creationDate":"2026-01-01T00:00:00+0000","textRange":{"startLine":3,"endLine":4,"startOffset":0,"endOffset":5}},
		{"key":"I2","rule":"py:S2","project":"p","component":"p","status":"OPEN","message":"no range"}]}`
	measures := `{"component":{"key":"p","name":"P","qualifier":"TRK","measures":[{"metric":"ncloc","value":"42","bestValue":false},
		{"metric":"new_coverage","periods":[{"index":1,"value":"80.0","bestValue":false}]},{"metric":"new_bugs"}]},
		"metrics":[{"key":"ncloc","name":"Lines","description":"Non commenting","domain":"Size","type":"INT","hidden":false,"custom":false,"qualitative":false}]}`
	tree := `{"paging":{"pageIndex":1,"pageSize":100,"total":3},"baseComponent":{"key":"p"},"components":[
		{"key":"p:a.py","name":"a.py","qualifier":"FIL","path":"src/a.py","measures":[{"metric":"coverage","value":"50.0"},{"metric":"line_coverage","value":"60"},{"metric":"lines_to_cover","value":"10"},{"metric":"duplicated_lines","value":"12"},{"metric":"duplicated_blocks","value":"1"},{"metric":"duplicated_lines_density","value":"40.0"}]},
		{"key":"p:b.py","name":"b.py","qualifier":"FIL","measures":[{"metric":"coverage","value":"100.0"},{"metric":"duplicated_lines","value":"0"}]},
		{"key":"p:c.py","name":"c.py","qualifier":"FIL","path":"src/c.py","measures":[]}]}`
	cases := []struct {
		tool     string
		args     map[string]any
		answers  map[string]answer
		requests []string // "METHOD path params"
		text     string
		isError  bool
	}{
		{
			tool:     "search_my_sonarqube_projects",
			args:     map[string]any{"q": "web"},
			answers:  map[string]answer{"/api/components/search": {body: `{"paging":{"pageIndex":1,"pageSize":500,"total":501},"components":[{"key":"p","name":"P","qualifier":"TRK","project":"p"}]}`}},
			requests: []string{"GET /api/components/search p=1&ps=500&q=web&qualifiers=TRK"},
			text:     `{"projects":[{"key":"p","name":"P"}],"paging":{"pageIndex":1,"pageSize":500,"total":501,"hasNextPage":true}}`,
		},
		{
			tool: "search_my_sonarqube_projects", args: map[string]any{"pageSize": 501},
			text: "Page size must be greater than 0 and less than or equal to 500", isError: true,
		},
		{
			tool:     "search_sonar_issues_in_projects",
			args:     map[string]any{"projectKeys": []any{"p"}, "files": []any{"p:a.py"}, "severities": []any{"HIGH", "LOW"}, "issueStatuses": []any{"OPEN"}, "inNewCodePeriod": false, "pageSize": 5, "branch": "dev"},
			answers:  map[string]answer{"/api/issues/search": {body: issues}},
			requests: []string{"GET /api/issues/search components=p,p:a.py&branch=dev&impactSeverities=HIGH,LOW&issueStatuses=OPEN&inNewCodePeriod=false&ps=5"},
			text: `{"issues":[{"key":"I1","rule":"py:S1","project":"p","component":"p:a.py","severity":"MAJOR","status":"OPEN","message":"Fix <this> & that",` +
				`"cleanCodeAttribute":"CLEAR","cleanCodeAttributeCategory":"INTENTIONAL","author":"","creationDate":"2026-01-01T00:00:00+0000","textRange":{"startLine":3,"endLine":4}},` +
				`{"key":"I2","rule":"py:S2","project":"p","component":"p","status":"OPEN","message":"no range"}],"paging":{"pageIndex":1,"pageSize":100,"total":1}}`,
		},
		{
			tool: "search_sonar_issues_in_projects", args: map[string]any{"inNewCodePeriod": true},
			text: "'inNewCodePeriod' requires exactly one project key or file", isError: true,
		},
		{
			tool:     "change_sonar_issue_status",
			args:     map[string]any{"key": "I1", "status": "falsepositive", "comment": "not a bug & fine"},
			answers:  map[string]answer{"/api/issues/do_transition": {body: `{}`}, "/api/issues/add_comment": {body: `{}`}},
			requests: []string{"POST /api/issues/do_transition issue=I1&transition=falsepositive", "POST /api/issues/add_comment issue=I1&text=not a bug & fine"},
			text:     `{"success":true,"message":"The issue status was successfully changed.","issueKey":"I1","newStatus":"falsepositive"}`,
		},
		{
			tool:     "change_sonar_issue_status",
			args:     map[string]any{"key": "I1", "status": "accept", "comment": "c"},
			answers:  map[string]answer{"/api/issues/do_transition": {body: `{}`}, "/api/issues/add_comment": {status: 400, body: `{"errors":[{"msg":"too long"}]}`}},
			requests: []string{"POST /api/issues/do_transition issue=I1&transition=accept", "POST /api/issues/add_comment issue=I1&text=c"},
			text:     "The issue status was changed to 'accept', but the comment could not be added: Error 400 on URL/api/issues/add_comment: too long",
			isError:  true,
		},
		{
			tool:     "get_project_quality_gate_status",
			args:     map[string]any{"projectKey": "p", "pullRequest": "12"},
			answers:  map[string]answer{"/api/qualitygates/project_status": {body: `{"projectStatus":{"status":"ERROR","ignoredConditions":false,"conditions":[{"status":"ERROR","metricKey":"new_coverage","comparator":"LT","errorThreshold":"80","actualValue":"10.0"},{"status":"OK","metricKey":"new_violations","comparator":"GT","errorThreshold":"0"}]}}`}},
			requests: []string{"GET /api/qualitygates/project_status projectKey=p&pullRequest=12"},
			text:     `{"status":"ERROR","conditions":[{"metricKey":"new_coverage","status":"ERROR","errorThreshold":"80","actualValue":"10.0"},{"metricKey":"new_violations","status":"OK","errorThreshold":"0"}]}`,
		},
		{
			tool: "get_project_quality_gate_status", args: map[string]any{"projectId": "id", "branch": "b"},
			text: "Project ID doesn't work with branches or pull requests", isError: true,
		},
		{
			tool: "get_project_quality_gate_status", args: map[string]any{},
			text: "Either 'analysisId', 'projectId' or 'projectKey' must be provided", isError: true,
		},
		{
			tool:     "list_quality_gates",
			answers:  map[string]answer{"/api/qualitygates/list": {body: `{"qualitygates":[{"name":"Sonar way","isDefault":true,"isBuiltIn":true,"caycStatus":"compliant","hasStandardConditions":false,"hasMQRConditions":false,"isAiCodeSupported":false,"actions":{"rename":false}},{"id":7,"name":"Old","isDefault":false,"isBuiltIn":false,"conditions":[{"id":1,"metric":"coverage","op":"LT","error":"80"}]}]}`}},
			requests: []string{"GET /api/qualitygates/list "},
			text:     `{"qualityGates":[{"name":"Sonar way","isDefault":true,"isBuiltIn":true,"caycStatus":"compliant","hasStandardConditions":false,"hasMQRConditions":false,"isAiCodeSupported":false},{"id":7,"name":"Old","isDefault":false,"isBuiltIn":false,"conditions":[{"metric":"coverage","op":"LT","error":80}]}]}`,
		},
		{
			tool:     "get_component_measures",
			args:     map[string]any{"projectKey": "p", "metricKeys": []any{"ncloc", "new_coverage", "new_bugs"}},
			answers:  map[string]answer{"/api/measures/component": {body: measures}},
			requests: []string{"GET /api/measures/component component=p&metricKeys=ncloc,new_coverage,new_bugs&additionalFields=metrics"},
			text: `{"component":{"key":"p","name":"P","qualifier":"TRK"},"measures":[{"metric":"ncloc","value":"42","bestValue":false},` +
				`{"metric":"new_coverage","value":"80.0","period":1,"bestValue":false},{"metric":"new_bugs"}],` +
				`"metrics":[{"key":"ncloc","name":"Lines","description":"Non commenting","domain":"Size","type":"INT","hidden":false,"custom":false}]}`,
		},
		{
			tool: "get_component_measures", args: map[string]any{"projectKey": "p", "branch": "b", "pullRequest": "1"},
			text: "Cannot use 'branch' and 'pullRequest' together. Use 'branch' for branch-based analysis (see list_branches) or 'pullRequest' for pull request analysis (see list_pull_requests).", isError: true,
		},
		{
			tool:     "search_metrics",
			args:     map[string]any{"pageIndex": 2, "pageSize": 1},
			answers:  map[string]answer{"/api/metrics/search": {body: `{"metrics":[{"id":"9","key":"ncloc","type":"INT","name":"Lines","domain":"Size","direction":-1,"qualitative":false,"hidden":false,"custom":false}],"total":90,"p":2,"ps":1}`}},
			requests: []string{"GET /api/metrics/search p=2&ps=1"},
			text:     `{"metrics":[{"id":"9","key":"ncloc","name":"Lines","domain":"Size","type":"INT","hidden":false,"custom":false}],"total":90,"page":2,"pageSize":1}`,
		},
		{
			tool:     "show_rule",
			args:     map[string]any{"key": "python:S1"},
			answers:  map[string]answer{"/api/rules/show": {body: `{"rule":{"key":"python:S1","repo":"python","name":"Name","htmlDesc":"<p>x</p>","severity":"MAJOR","type":"CODE_SMELL","lang":"py","langName":"Python","impacts":[{"softwareQuality":"MAINTAINABILITY","severity":"LOW"}],"descriptionSections":[{"key":"root_cause","content":"<p>why</p>"}]},"actives":[]}`}},
			requests: []string{"GET /api/rules/show key=python:S1"},
			text:     `{"key":"python:S1","name":"Name","severity":"MAJOR","type":"CODE_SMELL","lang":"py","langName":"Python","htmlDesc":"<p>x</p>","impacts":[{"softwareQuality":"MAINTAINABILITY","severity":"LOW"}],"descriptionSections":[{"content":"<p>why</p>"}]}`,
		},
		{
			tool:     "show_rule",
			args:     map[string]any{"key": "python:NOPE"},
			requests: []string{"GET /api/rules/show key=python:NOPE"},
			text:     "An error occurred during the tool execution: SonarQube answered with Error 404 on URL/api/rules/show?key=python%3ANOPE. Please verify your token is valid and the requested resource exists.",
			isError:  true,
		},
		{
			tool:     "search_security_hotspots",
			args:     map[string]any{"projectKey": "p", "status": "TO_REVIEW", "onlyMine": false, "files": []any{"src/a.py"}},
			answers:  map[string]answer{"/api/hotspots/search": {body: `{"paging":{"pageIndex":1,"pageSize":100,"total":1},"hotspots":[{"key":"H1","component":"p:a.py","project":"p","securityCategory":"weak-cryptography","vulnerabilityProbability":"LOW","status":"TO_REVIEW","line":14,"message":"m","author":"","creationDate":"d","updateDate":"u","textRange":{"startLine":14,"endLine":14,"startOffset":11,"endOffset":22},"flows":[],"ruleKey":"python:S4790"}],"components":[]}`}},
			requests: []string{"GET /api/hotspots/search project=p&files=src/a.py&status=TO_REVIEW&onlyMine=false"},
			text:     `{"hotspots":[{"key":"H1","component":"p:a.py","project":"p","securityCategory":"weak-cryptography","vulnerabilityProbability":"LOW","status":"TO_REVIEW","line":14,"message":"m","author":"","creationDate":"d","updateDate":"u","textRange":{"startLine":14,"endLine":14,"startOffset":11,"endOffset":22},"ruleKey":"python:S4790"}],"paging":{"pageIndex":1,"pageSize":100,"total":1}}`,
		},
		{
			tool: "search_security_hotspots", args: map[string]any{},
			text: "Either 'projectKey' or 'hotspotKeys' must be provided", isError: true,
		},
		{
			tool:     "show_security_hotspot",
			args:     map[string]any{"hotspotKey": "H1"},
			answers:  map[string]answer{"/api/hotspots/show": {body: `{"key":"H1","component":{"key":"p:a.py","qualifier":"FIL"},"project":{"key":"p"},"rule":{"key":"python:S4790","name":"Hash","securityCategory":"weak-cryptography","vulnerabilityProbability":"LOW","riskDescription":"r"},"status":"TO_REVIEW","line":14,"message":"m","creationDate":"d","updateDate":"u","textRange":{"startLine":14,"endLine":14,"startOffset":11,"endOffset":22},"comment":[{"key":"c"}],"canChangeStatus":true,"flows":[{"locations":[{"component":"p:a.py","msg":"here"}]}]}`}},
			requests: []string{"GET /api/hotspots/show hotspot=H1"},
			// Like upstream: categories fall back to the rule's, and the
			// API's "comment" list is not read (upstream maps "comments").
			text: `{"key":"H1","component":"p:a.py","project":"p","securityCategory":"weak-cryptography","vulnerabilityProbability":"LOW","status":"TO_REVIEW","line":14,"message":"m","creationDate":"d","updateDate":"u",` +
				`"textRange":{"startLine":14,"endLine":14,"startOffset":11,"endOffset":22},"flows":[{"locations":[{"component":"p:a.py","textRange":{},"msg":"here"}]}],"comments":[],` +
				`"rule":{"key":"python:S4790","name":"Hash","securityCategory":"weak-cryptography","vulnerabilityProbability":"LOW","riskDescription":"r"},"canChangeStatus":true}`,
		},
		{
			tool:     "change_security_hotspot_status",
			args:     map[string]any{"hotspotKey": "H1", "status": "REVIEWED", "resolution": "SAFE", "comment": "ok"},
			answers:  map[string]answer{"/api/hotspots/change_status": {status: 204}},
			requests: []string{"POST /api/hotspots/change_status hotspot=H1&status=REVIEWED&resolution=SAFE&comment=ok"},
			text:     `{"success":true,"message":"The Security Hotspot status was successfully changed.","hotspotKey":"H1","newStatus":"REVIEWED","newResolution":"SAFE"}`,
		},
		{
			tool: "change_security_hotspot_status", args: map[string]any{"hotspotKey": "H1", "status": "TO_REVIEW", "resolution": "SAFE"},
			text: "Resolution should not be provided when status is TO_REVIEW", isError: true,
		},
		{
			tool:     "change_security_hotspot_status",
			args:     map[string]any{"hotspotKey": "H1", "status": "TO_REVIEW"},
			answers:  map[string]answer{"/api/hotspots/change_status": {status: 403, body: `{"errors":[{"msg":"Insufficient privileges"}]}`}},
			requests: []string{"POST /api/hotspots/change_status hotspot=H1&status=TO_REVIEW"},
			text:     "An error occurred during the tool execution: SonarQube answered with Insufficient privileges. Please verify your token has the required permissions for this operation.",
			isError:  true,
		},
		{
			tool:     "get_duplications",
			args:     map[string]any{"key": "p:b.py"},
			answers:  map[string]answer{"/api/duplications/show": {body: `{"duplications":[{"blocks":[{"from":1,"size":17,"_ref":"2"},{"from":3,"size":17,"_ref":"1"},{"from":5,"size":1,"_ref":"9"}]}],"files":{"2":{"key":"p:b.py","name":"b.py","projectName":"P"},"1":{"key":"p:a.py","name":"a.py","projectName":"P"}}}`}},
			requests: []string{"GET /api/duplications/show key=p:b.py"},
			text:     `{"duplications":[{"blocks":[{"from":1,"size":17,"fileName":"b.py","fileKey":"p:b.py"},{"from":3,"size":17,"fileName":"a.py","fileKey":"p:a.py"},{"from":5,"size":1,"fileName":"","fileKey":""}]}],"files":[{"key":"p:b.py","name":"b.py"},{"key":"p:a.py","name":"a.py"}]}`,
		},
		{
			tool:    "search_duplicated_files",
			args:    map[string]any{"projectKey": "p"},
			answers: map[string]answer{"/api/measures/component": {body: `{"component":{"key":"p","measures":[{"metric":"duplicated_lines","value":"12"},{"metric":"duplicated_lines_density","value":"5.1"}]}}`}, "/api/measures/component_tree": {body: tree}},
			requests: []string{
				"GET /api/measures/component component=p&metricKeys=duplicated_lines,duplicated_blocks,duplicated_lines_density&additionalFields=metrics",
				"GET /api/measures/component_tree component=p&metricKeys=duplicated_lines,duplicated_blocks,duplicated_lines_density&qualifiers=FIL&ps=500&p=1&strategy=leaves&additionalFields=metrics",
			},
			text: `{"files":[{"key":"p:a.py","name":"a.py","path":"src/a.py","duplicatedLines":12,"duplicatedBlocks":1,"duplicatedLinesDensity":"40.0"}],"paging":{"pageIndex":1,"pageSize":1,"total":1},"summary":{"totalDuplicatedLines":12,"overallDuplicationDensity":"5.1"}}`,
		},
		{
			tool:    "search_duplicated_files",
			args:    map[string]any{"projectKey": "p", "pageIndex": 2},
			answers: map[string]answer{"/api/measures/component": {body: `{"component":{"key":"p","measures":[]}}`}, "/api/measures/component_tree": {body: tree}},
			requests: []string{
				"GET /api/measures/component component=p&metricKeys=duplicated_lines,duplicated_blocks,duplicated_lines_density&additionalFields=metrics",
				"GET /api/measures/component_tree component=p&metricKeys=duplicated_lines,duplicated_blocks,duplicated_lines_density&qualifiers=FIL&ps=500&p=2&strategy=leaves&additionalFields=metrics",
			},
			text: `{"files":[{"key":"p:a.py","name":"a.py","path":"src/a.py","duplicatedLines":12,"duplicatedBlocks":1,"duplicatedLinesDensity":"40.0"}],"paging":{"pageIndex":1,"pageSize":100,"total":3}}`,
		},
		{
			tool:     "get_file_coverage_details",
			args:     map[string]any{"key": "p:src/a.py"},
			answers:  map[string]answer{"/api/sources/lines": {body: `{"sources":[{"line":1,"code":"x"},{"line":2,"code":"x","lineHits":3,"conditions":4,"coveredConditions":2},{"line":3,"code":"x","lineHits":0,"conditions":2},{"line":4,"code":"x","lineHits":1}]}`}},
			requests: []string{"GET /api/sources/lines key=p:src/a.py"},
			text: `{"fileKey":"p:src/a.py","filePath":"src/a.py","summary":{"totalLines":4,"coverableLines":3,"coveredLines":2,"uncoveredLines":1,"lineCoveragePercent":66.66666666666667,` +
				`"totalConditions":6,"coveredConditions":2,"uncoveredConditions":4,"branchCoveragePercent":33.333333333333336},"uncoveredLines":[{"lineNumber":3}],` +
				`"partiallyConditionalLines":[{"lineNumber":2,"totalConditions":4,"coveredConditions":2,"uncoveredConditions":2},{"lineNumber":3,"totalConditions":2,"coveredConditions":0,"uncoveredConditions":2}]}`,
		},
		{
			tool:     "get_file_coverage_details",
			args:     map[string]any{"key": "nokey"},
			answers:  map[string]answer{"/api/sources/lines": {body: `{"sources":[]}`}},
			requests: []string{"GET /api/sources/lines key=nokey"},
			text:     `{"fileKey":"nokey","summary":{"totalLines":0,"coverableLines":0,"coveredLines":0,"uncoveredLines":0,"lineCoveragePercent":100.0,"totalConditions":0,"coveredConditions":0,"uncoveredConditions":0,"branchCoveragePercent":100.0},"uncoveredLines":[],"partiallyConditionalLines":[]}`,
		},
		{
			tool:     "get_file_coverage_details",
			args:     map[string]any{"key": "p:gone.py"},
			requests: []string{"GET /api/sources/lines key=p:gone.py"},
			text:     "Failed to retrieve coverage details: SonarQube answered with Error 404 on URL/api/sources/lines?key=p%3Agone.py",
			isError:  true,
		},
		{
			tool:    "search_files_by_coverage",
			args:    map[string]any{"projectKey": "p", "maxCoverage": 60, "pageSize": 900},
			answers: map[string]answer{"/api/measures/component": {body: `{"component":{"key":"p","measures":[{"metric":"coverage","value":"75"},{"metric":"lines_to_cover","value":"20"}]}}`}, "/api/measures/component_tree": {body: tree}},
			requests: []string{
				"GET /api/measures/component component=p&metricKeys=coverage,lines_to_cover,uncovered_lines&additionalFields=metrics",
				"GET /api/measures/component_tree component=p&metricKeys=coverage,line_coverage,branch_coverage,lines_to_cover,uncovered_lines,conditions_to_cover,uncovered_conditions&qualifiers=FIL&ps=500&p=1&strategy=all&s=metric&metricSort=coverage&asc=true",
			},
			text: `{"projectKey":"p","totalFiles":3,"filesReturned":1,"pageIndex":1,"pageSize":500,"projectSummary":{"coverage":75.0,"linesToCover":20},` +
				`"files":[{"key":"p:a.py","path":"src/a.py","coverage":50.0,"lineCoverage":60.0,"linesToCover":10}]}`,
		},
		{
			tool: "search_files_by_coverage", args: map[string]any{"projectKey": "p", "maxCoverage": 101},
			text: "maxCoverage must be between 0 and 100", isError: true,
		},
		{
			tool:     "list_branches",
			args:     map[string]any{"projectKey": "p"},
			answers:  map[string]answer{"/api/project_branches/list": {body: `{"branches":[{"name":"main","isMain":true,"type":"BRANCH","status":{"qualityGateStatus":"OK"},"analysisDate":"d","branchId":"b1"},{"name":"dev","isMain":false,"type":"BRANCH","status":{"qualityGateStatus":"WEIRD"},"branchId":"b2"}]}`}},
			requests: []string{"GET /api/project_branches/list project=p"},
			text:     `{"projectKey":"p","totalBranches":2,"branches":[{"name":"main","isMain":true,"qualityGateStatus":"OK","analysisDate":"d","branchId":"b1"},{"name":"dev","isMain":false,"branchId":"b2"}]}`,
		},
		{
			tool:     "list_pull_requests",
			args:     map[string]any{"projectKey": "p"},
			answers:  map[string]answer{"/api/project_pull_requests/list": {body: `{"pullRequests":[{"key":"12","title":"Fix","branch":"fix","base":"main"}]}`}},
			requests: []string{"GET /api/project_pull_requests/list project=p"},
			text:     `{"projectKey":"p","totalPullRequests":1,"pullRequests":[{"key":"12","title":"Fix","branch":"fix"}]}`,
		},
		{
			tool:     "list_pull_requests",
			args:     map[string]any{"projectKey": "p"},
			answers:  map[string]answer{"/api/project_pull_requests/list": {status: 500, body: `oops`}},
			requests: []string{"GET /api/project_pull_requests/list project=p"},
			text:     "An error occurred during the tool execution: SonarQube answered with Error 500 on URL/api/project_pull_requests/list?project=p",
			isError:  true,
		},
	}
	seen := map[string]bool{}
	for _, c := range cases {
		seen[c.tool] = true
		t.Run(c.tool, func(t *testing.T) {
			e, f, base := newEngine(t, c.answers)
			r := call(t, e, c.tool, c.args)
			want := strings.ReplaceAll(c.text, "URL/", base+"/")
			if r.Content[0].Text != want || r.IsError != c.isError {
				t.Errorf("result (isError %v):\n got %s\nwant %s", r.IsError, r.Content[0].Text, want)
			}
			var reqs []string
			for _, q := range f.requests {
				if !strings.HasSuffix(q, " Bearer tok") {
					t.Errorf("request without the caller's token: %s", q)
				}
				reqs = append(reqs, strings.TrimSuffix(q, " Bearer tok"))
			}
			if !reflect.DeepEqual(reqs, c.requests) {
				t.Errorf("requests:\n got %q\nwant %q", reqs, c.requests)
			}
		})
	}
	for n := range handlers {
		if !seen[n] {
			t.Errorf("no test case for %s", n)
		}
	}
}

func TestRejectedTokenIsHTTP401(t *testing.T) {
	e, _, _ := newEngine(t, map[string]answer{"/api/qualitygates/list": {status: 401}})
	if code, _ := rpc(t, e, "tools/call", map[string]any{"name": "list_quality_gates", "arguments": map[string]any{}}); code != http.StatusUnauthorized {
		t.Errorf("HTTP %d, want 401 so the shim refreshes the token", code)
	}
}

// The SDK rejects arguments against the inputSchema before the tool runs;
// these texts are what sonarqube-mcp 1.34 answered.
func TestSchemaValidation(t *testing.T) {
	cases := []struct {
		tool string
		args string
		want string
	}{
		{"change_sonar_issue_status", `{"status":"nope","x":1,"comment":{}}`,
			`[/comment: object found, string expected, /status: does not have a value in the enumeration ["accept", "falsepositive", "reopen"], : property 'x' is not defined in the schema and the schema does not allow additional properties, : required property 'key' not found]`},
		{"search_sonar_issues_in_projects", `{"pageSize":"5","inNewCodePeriod":"yes","projectKeys":"x","tags":[1,true],"foo":1}`,
			`[/inNewCodePeriod: string found, boolean expected, /pageSize: string found, number expected, /projectKeys: string found, array expected, /tags/0: integer found, string expected, /tags/1: boolean found, string expected, : property 'foo' is not defined in the schema and the schema does not allow additional properties]`},
		{"search_sonar_issues_in_projects", `{"severities":["BAD","LOW","X"],"impactSoftwareQualities":["Z"]}`,
			`[/impactSoftwareQualities/0: does not have a value in the enumeration ["MAINTAINABILITY", "RELIABILITY", "SECURITY"], /severities/0: does not have a value in the enumeration ["INFO", "LOW", "MEDIUM", "HIGH", "BLOCKER"], /severities/2: does not have a value in the enumeration ["INFO", "LOW", "MEDIUM", "HIGH", "BLOCKER"]]`},
		{"change_sonar_issue_status", `null`, `[: required property 'key' not found, : required property 'status' not found]`},
		{"search_metrics", `{"pageSize":null}`, `[/pageSize: null found, number expected]`},
		{"list_quality_gates", `{"a":1,"b":2}`,
			`[: property 'a' is not defined in the schema and the schema does not allow additional properties, : property 'b' is not defined in the schema and the schema does not allow additional properties]`},
	}
	for _, c := range cases {
		e, f, _ := newEngine(t, nil)
		body := fmt.Sprintf(`{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":%q,"arguments":%s}}`, c.tool, c.args)
		rec := httptest.NewRecorder()
		e.ServeHTTP(rec, httptest.NewRequest(http.MethodPost, "/mcp", strings.NewReader(body)))
		var m message
		_ = json.Unmarshal(rec.Body.Bytes(), &m)
		var r result
		_ = json.Unmarshal(m.Result, &r)
		want := fmt.Sprintf("Tool (%s) input validation failed: Validation failed: JSON schema validation errors: %s", c.tool, c.want)
		if !r.IsError || len(r.Content) != 1 || r.Content[0].Text != want {
			t.Errorf("%s %s:\n got %s\nwant %s", c.tool, c.args, m.Result, want)
		}
		if len(f.requests) != 0 {
			t.Errorf("%s: called SonarQube despite invalid arguments: %v", c.tool, f.requests)
		}
	}
	// A fraction passes the schema (number) and fails in the tool, as upstream.
	e, _, _ := newEngine(t, nil)
	if r := call(t, e, "search_metrics", map[string]any{"pageSize": 2.5}); r.Content[0].Text != "An error occurred during the tool execution: pageSize must be a 32-bit integer" {
		t.Errorf("fraction: %s", r.Content[0].Text)
	}
}

func TestJavaDoubleFormat(t *testing.T) {
	for f, want := range map[float64]string{100: "100.0", 66.66666666666667: "66.66666666666667", 0: "0.0", 0.5: "0.5", 1e7: "1.0E7", 0.0001: "1.0E-4", 12345678.9: "1.23456789E7"} {
		if b, _ := jdouble(f).MarshalJSON(); string(b) != want {
			t.Errorf("%v: %s, want %s", f, b, want)
		}
	}
}
