package mcp

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/BrainerVirus/sonarless-mcp/internal/mcp/native"
)

// upstreamShim is a shim whose cached tool list is the real upstream one
// (the native engine's tools.json), with no project to default to.
func upstreamShim(t *testing.T) *Shim {
	t.Helper()
	s := newTestShim(t)
	s.Project = nil
	s.local().inject.Store(false)
	list, _ := json.Marshal(map[string]any{"tools": native.Tools()})
	s.store("tools/list", list)
	return s
}

func TestGivenAWrongArgumentShapeWhenCalledThenTheShimRewritesItToTheSchema(t *testing.T) {
	s := upstreamShim(t)
	cases := []struct {
		name, in string
		want     map[string]any
		note     string
	}{
		{"projects sent as a JSON-encoded string becomes the projectKeys array",
			`{"name":"search_sonar_issues_in_projects","arguments":{"projects":"[\"acme-billing\"]","sinceLeakPeriod":"true"}}`,
			map[string]any{"projectKeys": []any{"acme-billing"}, "inNewCodePeriod": true}, `read "projects" as "projectKeys"`},
		{"a comma-separated string becomes an array",
			`{"name":"search_sonar_issues_in_projects","arguments":{"projectKeys":"acme-billing","issueStatuses":"OPEN, CONFIRMED"}}`,
			map[string]any{"projectKeys": []any{"acme-billing"}, "issueStatuses": []any{"OPEN", "CONFIRMED"}}, ""},
		{"a single string for an array is wrapped",
			`{"name":"search_sonar_issues_in_projects","arguments":{"projectKey":"acme-billing"}}`,
			map[string]any{"projectKeys": []any{"acme-billing"}}, `read "projectKey" as "projectKeys"`},
		{"enum values in the wrong case are fixed",
			`{"name":"search_sonar_issues_in_projects","arguments":{"projectKeys":["acme-billing"],"severities":["high","Blocker"]}}`,
			map[string]any{"projectKeys": []any{"acme-billing"}, "severities": []any{"HIGH", "BLOCKER"}}, ""},
		{"Web API paging names and numbers as strings",
			`{"name":"search_sonar_issues_in_projects","arguments":{"projectKeys":["acme-billing"],"ps":"20","p":2}}`,
			map[string]any{"projectKeys": []any{"acme-billing"}, "pageSize": float64(20), "pageIndex": float64(2)}, `read "ps" as "pageSize"`},
		{"inNewCodePeriod on the hotspot search is its sinceLeakPeriod",
			`{"name":"search_security_hotspots","arguments":{"projectKey":"acme-billing","inNewCodePeriod":true}}`,
			map[string]any{"projectKey": "acme-billing", "sinceLeakPeriod": true}, `read "inNewCodePeriod" as "sinceLeakPeriod"`},
		{"a one-element array sent as a string for a string argument is unwrapped",
			`{"name":"search_security_hotspots","arguments":{"projectKey":"acme-billing","status":"[\"to_review\"]"}}`,
			map[string]any{"projectKey": "acme-billing", "status": "TO_REVIEW"}, ""},
		{"a boolean sent as a string",
			`{"name":"search_security_hotspots","arguments":{"projectKey":"acme-billing","onlyMine":"false"}}`,
			map[string]any{"projectKey": "acme-billing", "onlyMine": false}, ""},
		{"a rule key under the Web API name",
			`{"name":"show_rule","arguments":{"rule":"java:S1192"}}`,
			map[string]any{"key": "java:S1192"}, `read "rule" as "key"`},
		{"a file key under component on the coverage tool",
			`{"name":"get_file_coverage_details","arguments":{"component":"acme-billing:src/app.ts"}}`,
			map[string]any{"key": "acme-billing:src/app.ts"}, `read "component" as "key"`},
		{"a new-code filter on a tool without one is dropped with a note",
			`{"name":"get_component_measures","arguments":{"projectKey":"acme-billing","sinceLeakPeriod":true,"metrics":"coverage,bugs"}}`,
			map[string]any{"projectKey": "acme-billing", "metricKeys": []any{"coverage", "bugs"}}, `ignored "sinceLeakPeriod": get_component_measures has no new-code filter`},
		{"an alias given together with its real name keeps the real one",
			`{"name":"search_sonar_issues_in_projects","arguments":{"projects":["other"],"projectKeys":["acme-billing"]}}`,
			map[string]any{"projectKeys": []any{"acme-billing"}}, `ignored "projects"`},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			out, notes, err := s.fillDefaults(s.local(), json.RawMessage(tc.in))
			if err != nil {
				t.Fatal(err)
			}
			if got := args(t, out); !reflect.DeepEqual(got, tc.want) {
				t.Errorf("got %#v\nwant %#v", got, tc.want)
			}
			if joined := strings.Join(notes, " "); !strings.Contains(joined, tc.note) {
				t.Errorf("notes %q, want %q", joined, tc.note)
			}
		})
	}
}

func TestGivenAValidCallWhenCalledThenItIsForwardedByteForByte(t *testing.T) {
	s := upstreamShim(t)
	for _, in := range []string{
		`{"name":"search_sonar_issues_in_projects","arguments":{"projectKeys":["acme-billing"],"pageSize":20,"issueStatuses":["OPEN","CONFIRMED"],"inNewCodePeriod":true}}`,
		`{"name":"search_security_hotspots","arguments":{"status":"TO_REVIEW","projectKey":"acme-billing","sinceLeakPeriod":false}}`,
		`{"name":"get_component_measures","arguments":{"metricKeys":["coverage"],"projectKey":"acme-billing","branch":"main"}}`,
		`{"name":"search_files_by_coverage","arguments":{"projectKey":"acme-billing","maxCoverage":80.5,"pageIndex":1}}`,
		`{"name":"show_rule","arguments":{"key":"java:S1192"}}`,
		`{"name":"list_quality_gates","arguments":{}}`,
		`{"name":"list_quality_gates"}`,
	} {
		out, notes, err := s.fillDefaults(s.local(), json.RawMessage(in))
		if err != nil || len(notes) > 0 || string(out) != in {
			t.Errorf("%s\nforwarded as %s (notes %v, err %v)", in, out, notes, err)
		}
	}
}

func TestGivenAnUnknownArgumentWhenCalledThenTheErrorListsTheValidOnes(t *testing.T) {
	s := upstreamShim(t)
	_, _, err := s.fillDefaults(s.local(), json.RawMessage(
		`{"name":"get_file_coverage_details","arguments":{"key":"acme-billing:src/app.ts","from":"425","to":"845"}}`))
	want := `get_file_coverage_details has no argument "from", "to". Its arguments are: branch, key, pullRequest.`
	if err == nil || err.Error() != want {
		t.Errorf("err = %v\nwant %s", err, want)
	}
	// A tool whose schema allows extra arguments gets them unchanged.
	s.store("tools/list", json.RawMessage(toolsList))
	if _, _, err := s.fillDefaults(s.local(), json.RawMessage(`{"name":"show_rule","arguments":{"key":"k","extra":1}}`)); err != nil {
		t.Error(err)
	}
}

func TestGivenFilesAndTheirProjectWhenSearchingIssuesThenOnlyTheFilesScopeTheSearch(t *testing.T) {
	s := upstreamShim(t)
	s.Project = nil
	got := args(t, filled(t, s, s.local(), `{"name":"search_sonar_issues_in_projects","arguments":{"projectKeys":["acme-billing"],"files":["acme-billing:src/a.ts"]}}`))
	if want := map[string]any{"files": []any{"acme-billing:src/a.ts"}}; !reflect.DeepEqual(got, want) {
		t.Errorf("got %v, want %v", got, want)
	}
	// A project the files are not in stays: the agent asked for both.
	got = args(t, filled(t, s, s.local(), `{"name":"search_sonar_issues_in_projects","arguments":{"projectKeys":["acme-web"],"files":["acme-billing:src/a.ts"]}}`))
	if len(got) != 2 {
		t.Errorf("dropped an unrelated project: %v", got)
	}
}

// issueSonar is a SonarQube whose /api/issues/search behaves like the real
// one: components of different qualifiers in one query are a 400.
type issueSonar struct {
	mu       sync.Mutex
	issues   map[string]int // component -> number of issues
	searches []string
}

func qualifier(component string) string {
	switch {
	case !strings.Contains(component, ":"):
		return "TRK"
	case strings.Contains(component, ":test/"):
		return "UTS"
	}
	return "FIL"
}

func (f *issueSonar) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.URL.Path != "/api/issues/search" {
		w.WriteHeader(http.StatusNotFound)
		return
	}
	q := r.URL.Query()
	f.mu.Lock()
	f.searches = append(f.searches, q.Get("components")+" p="+q.Get("p")+" ps="+q.Get("ps"))
	f.mu.Unlock()
	comps := strings.Split(q.Get("components"), ",")
	quals := map[string]bool{}
	var found []string
	for _, c := range comps {
		if q := qualifier(c); !quals[q] {
			quals[q] = true
			found = append(found, q)
		}
	}
	if len(found) > 1 {
		w.WriteHeader(http.StatusBadRequest)
		fmt.Fprintf(w, `{"errors":[{"msg":"All components must have the same qualifier, found %s"}]}`, strings.Join(found, ","))
		return
	}
	var all []string
	for _, c := range comps {
		for i := 1; i <= f.issues[c]; i++ {
			all = append(all, fmt.Sprintf("%s#%d", c, i))
		}
	}
	p, ps := atoiOr(q.Get("p"), 1), atoiOr(q.Get("ps"), 100)
	lo, hi := min((p-1)*ps, len(all)), min(p*ps, len(all))
	var items []string
	for _, k := range all[lo:hi] {
		items = append(items, fmt.Sprintf(`{"key":%q,"component":%q}`, k, strings.Split(k, "#")[0]))
	}
	fmt.Fprintf(w, `{"paging":{"pageIndex":%d,"pageSize":%d,"total":%d},"issues":[%s]}`, p, ps, len(all), strings.Join(items, ","))
}

func atoiOr(s string, def int) int {
	if n, err := strconv.Atoi(s); err == nil {
		return n
	}
	return def
}

// engines runs a test once with the native engine in process and once with
// an MCP server over HTTP, as the Java engine is reached.
func engines(t *testing.T, f *issueSonar, run func(t *testing.T, s *Shim)) {
	sonar := httptest.NewServer(f)
	t.Cleanup(sonar.Close)
	for _, engine := range []string{"native", "java"} {
		t.Run(engine, func(t *testing.T) {
			f.mu.Lock()
			f.searches = nil
			f.mu.Unlock()
			s := upstreamShim(t)
			b := &Backend{Name: "local", About: "the local SonarQube", APIURL: sonar.URL,
				Ensure: func(context.Context) error { return nil },
				Token:  func(context.Context, bool) (string, error) { return "t", nil }}
			if engine == "native" {
				b.Engine = &native.Engine{BaseURL: sonar.URL, Version: "test"}
			} else {
				// The container's HTTP endpoint; the native engine mirrors its answers.
				srv := httptest.NewServer(&native.Engine{BaseURL: sonar.URL, Version: "test"})
				t.Cleanup(srv.Close)
				b.MCPURL = srv.URL
			}
			s.Backends = []*Backend{b}
			s.http = &http.Client{}
			s.booted = make(chan struct{})
			close(s.booted)
			run(t, s)
		})
	}
}

// call sends one tools/call through the shim and returns its result.
func call(t *testing.T, s *Shim, tool, arguments string) (text string, notes string, isError bool) {
	t.Helper()
	var replies []message
	s.handle(context.Background(), message{JSONRPC: "2.0", ID: json.RawMessage("1"), Method: "tools/call",
		Params: json.RawMessage(fmt.Sprintf(`{"name":%q,"arguments":%s}`, tool, arguments))},
		func(m message) { replies = append(replies, m) })
	if len(replies) != 1 || replies[0].Error != nil {
		t.Fatalf("replies = %+v", replies)
	}
	var r struct {
		Content []struct{ Text string } `json:"content"`
		IsError bool                    `json:"isError"`
	}
	if err := json.Unmarshal(replies[0].Result, &r); err != nil || len(r.Content) == 0 {
		t.Fatalf("result = %s", replies[0].Result)
	}
	for _, c := range r.Content[1:] {
		notes += c.Text
	}
	return r.Content[0].Text, notes, r.IsError
}

func issueKeys(t *testing.T, text string) (keys []string, total int) {
	t.Helper()
	var p struct {
		Issues []struct{ Key string } `json:"issues"`
		Paging struct{ Total int }    `json:"paging"`
	}
	if err := json.Unmarshal([]byte(text), &p); err != nil {
		t.Fatalf("%v: %s", err, text)
	}
	for _, i := range p.Issues {
		keys = append(keys, i.Key)
	}
	return keys, p.Paging.Total
}

func TestGivenTheRetroCallWhenSentToEitherEngineThenItSucceeds(t *testing.T) {
	f := &issueSonar{issues: map[string]int{"acme-billing": 3}}
	engines(t, f, func(t *testing.T, s *Shim) {
		text, notes, isErr := call(t, s, "search_sonar_issues_in_projects",
			`{"projects":"[\"acme-billing\"]","sinceLeakPeriod":"true","server":"local"}`)
		if isErr {
			t.Fatalf("failed: %s", text)
		}
		if keys, total := issueKeys(t, text); total != 3 || len(keys) != 3 {
			t.Errorf("keys %v total %d", keys, total)
		}
		if !strings.Contains(notes, `read "projects" as "projectKeys"`) || !strings.Contains(notes, `read "sinceLeakPeriod" as "inNewCodePeriod"`) {
			t.Errorf("notes = %q", notes)
		}
		text, _, isErr = call(t, s, "get_file_coverage_details", `{"key":"acme-billing:src/a.ts","from":"1"}`)
		if !isErr || !strings.Contains(text, `has no argument "from". Its arguments are: branch, key, pullRequest.`) {
			t.Errorf("unknown argument: %s", text)
		}
	})
}

func TestGivenSourceAndTestFilesWhenSearchingIssuesThenEachIsSearchedAndMerged(t *testing.T) {
	files := []string{"acme-billing:src/a.ts", "acme-billing:test/a.spec.ts", "acme-billing:src/b.ts"}
	f := &issueSonar{issues: map[string]int{files[0]: 3, files[1]: 0, files[2]: 4}}
	engines(t, f, func(t *testing.T, s *Shim) {
		list, _ := json.Marshal(files)
		// projectKeys too, as agents send it: it only scopes the files.
		text, notes, isErr := call(t, s, "search_sonar_issues_in_projects",
			fmt.Sprintf(`{"projectKeys":["acme-billing"],"files":%s,"issueStatuses":["OPEN"]}`, list))
		if isErr {
			t.Fatalf("failed: %s", text)
		}
		keys, total := issueKeys(t, text)
		want := []string{files[0] + "#1", files[0] + "#2", files[0] + "#3", files[2] + "#1", files[2] + "#2", files[2] + "#3", files[2] + "#4"}
		if total != 7 || !reflect.DeepEqual(keys, want) {
			t.Errorf("keys %v (total %d), want %v", keys, total, want)
		}
		if !strings.Contains(notes, "searched on its own") {
			t.Errorf("notes = %q", notes)
		}

		// Page 2 of size 2 spans the end of one file and the next.
		text, _, _ = call(t, s, "search_sonar_issues_in_projects",
			fmt.Sprintf(`{"files":%s,"pageSize":2,"pageIndex":2}`, list))
		keys, total = issueKeys(t, text)
		if want := []string{files[0] + "#3", files[2] + "#1"}; total != 7 || !reflect.DeepEqual(keys, want) {
			t.Errorf("page 2: keys %v (total %d), want %v", keys, total, want)
		}
		text, _, _ = call(t, s, "search_sonar_issues_in_projects",
			fmt.Sprintf(`{"files":%s,"pageSize":2,"pageIndex":4}`, list))
		if keys, _ = issueKeys(t, text); !reflect.DeepEqual(keys, []string{files[2] + "#4"}) {
			t.Errorf("last page: %v", keys)
		}
		text, _, _ = call(t, s, "search_sonar_issues_in_projects",
			fmt.Sprintf(`{"files":%s,"pageSize":2,"pageIndex":9}`, list))
		if keys, total = issueKeys(t, text); len(keys) != 0 || total != 7 {
			t.Errorf("past the end: %v (total %d)", keys, total)
		}
	})
}

func TestGivenManyFilesOfOneKindWhenSearchingIssuesThenOneQueryIsSent(t *testing.T) {
	var files []string
	counts := map[string]int{}
	for i := 0; i < 30; i++ {
		files = append(files, fmt.Sprintf("acme-billing:src/f%02d.ts", i))
		counts[files[i]] = 1
	}
	f := &issueSonar{issues: counts}
	engines(t, f, func(t *testing.T, s *Shim) {
		list, _ := json.Marshal(files)
		text, notes, isErr := call(t, s, "search_sonar_issues_in_projects", fmt.Sprintf(`{"files":%s}`, list))
		if isErr || notes != "" {
			t.Fatalf("failed: %s %s", text, notes)
		}
		if _, total := issueKeys(t, text); total != 30 {
			t.Errorf("total %d", total)
		}
		f.mu.Lock()
		defer f.mu.Unlock()
		if len(f.searches) != 1 {
			t.Errorf("%d searches, want 1", len(f.searches))
		}
	})
}

func TestGivenTooManyMixedFilesWhenSearchingIssuesThenTheAgentGetsAHint(t *testing.T) {
	var files []string
	for i := 0; i <= maxSplit; i++ {
		files = append(files, fmt.Sprintf("acme-billing:src/f%02d.ts", i))
	}
	files = append(files, "acme-billing:test/x.spec.ts")
	engines(t, &issueSonar{issues: map[string]int{}}, func(t *testing.T, s *Shim) {
		list, _ := json.Marshal(files)
		text, _, isErr := call(t, s, "search_sonar_issues_in_projects", fmt.Sprintf(`{"files":%s}`, list))
		if !isErr || !strings.Contains(text, "pass fewer files per call") {
			t.Errorf("got %s", text)
		}
	})
}
