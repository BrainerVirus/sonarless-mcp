package mcp

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/mcp/native"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
)

// fakeRemoteSonar is a remote SonarQube that knows keys, with an MCP
// endpoint at /mcp whose get_component_measures fails on unknown keys like
// the real server. calls records the projectKey of each tool call.
type fakeRemoteSonar struct {
	keys  []string
	mu    sync.Mutex
	calls []string
}

// setKeys changes the projects the server knows (a project renamed or moved).
func (f *fakeRemoteSonar) setKeys(keys ...string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.keys = keys
}

func (f *fakeRemoteSonar) serve(t *testing.T) *httptest.Server {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		f.mu.Lock()
		keys := slices.Clone(f.keys)
		f.mu.Unlock()
		switch r.URL.Path {
		case "/api/system/status":
			_, _ = io.WriteString(w, `{"status":"UP"}`)
		case "/api/components/show":
			if slices.Contains(keys, q.Get("component")) {
				_, _ = io.WriteString(w, `{"component":{}}`)
				return
			}
			http.Error(w, `{"errors":[{"msg":"Component key not found"}]}`, http.StatusNotFound)
		case "/api/components/search":
			var comps []map[string]string
			for _, k := range keys {
				comps = append(comps, map[string]string{"key": k, "name": k})
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"paging": map[string]int{"total": len(keys)}, "components": comps})
		case "/api/measures/component": // for the native engine
			if !slices.Contains(keys, q.Get("component")) {
				http.Error(w, `{"errors":[{"msg":"not found"}]}`, http.StatusNotFound)
				return
			}
			_, _ = io.WriteString(w, `{"component":{"key":"`+q.Get("component")+`","name":"x","qualifier":"TRK","measures":[]}}`)
		case "/mcp":
			var m struct {
				ID     json.RawMessage
				Params struct {
					Arguments map[string]any
				}
			}
			_ = json.NewDecoder(r.Body).Decode(&m)
			key, _ := m.Params.Arguments["projectKey"].(string)
			f.mu.Lock()
			f.calls = append(f.calls, key)
			f.mu.Unlock()
			res := map[string]any{"content": []map[string]string{{"type": "text", "text": "measures of " + key}}}
			if !slices.Contains(keys, key) {
				res = map[string]any{"isError": true, "content": []map[string]string{{"type": "text", "text": "SonarQube answered with Error 404"}}}
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"jsonrpc": "2.0", "id": m.ID, "result": res})
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)
	return srv
}

// remoteKeyShim runs a shim for workspace dir "billing-service" (key from the
// directory name) with a remote "work" on f.
func remoteKeyShim(t *testing.T, f *fakeRemoteSonar, dir string, keyMap map[string]string, nativeEngine bool) (func(int, string) map[string]any, *Backend) {
	t.Helper()
	s := newTestShim(t)
	s.Project = &project.Project{Root: "/src/" + dir, Key: dir, KeySource: "directory name"}
	srv := f.serve(t)
	local := s.local()
	local.APIURL = srv.URL
	local.Ensure = func(context.Context) error { return nil }
	local.Token = func(context.Context, bool) (string, error) { return "t", nil }
	work := &Backend{Name: "work", About: "remote CI server", APIURL: srv.URL, MCPURL: srv.URL + "/mcp", Remote: true, KeyMap: keyMap,
		Ensure: func(context.Context) error { return nil },
		Token:  func(context.Context, bool) (string, error) { return "t", nil }}
	if nativeEngine {
		work.MCPURL, work.Engine = "", &native.Engine{BaseURL: srv.URL, Version: "test"}
	}
	s.Backends = append(s.Backends, work)
	send, msgs := runShim(t, s)
	call := func(id int, args string) map[string]any {
		t.Helper()
		send(`{"jsonrpc":"2.0","id":` + itoa(id) + `,"method":"tools/call","params":{"name":"get_component_measures","arguments":` + args + `}}`)
		for {
			m := next(t, msgs, 10*time.Second)
			if m["id"] == float64(id) {
				return m
			}
		}
	}
	return call, work
}

func itoa(i int) string { b, _ := json.Marshal(i); return string(b) }

// replyText joins the text content of a tool result (or the error message).
func replyText(m map[string]any) (string, bool) {
	if e, ok := m["error"].(map[string]any); ok {
		msg, _ := e["message"].(string)
		return msg, true
	}
	res, _ := m["result"].(map[string]any)
	var parts []string
	content, _ := res["content"].([]any)
	for _, c := range content {
		if t, _ := c.(map[string]any)["text"].(string); t != "" {
			parts = append(parts, t)
		}
	}
	isErr, _ := res["isError"].(bool)
	return strings.Join(parts, "\n"), isErr
}

func TestRemoteProjectKeyInTheShim(t *testing.T) {
	keys := []string{"com.acme:billing-service", "com.acme:billing-ui", "com.acme:ledger"}

	t.Run("Given one strong match on the remote, when a tool omits projectKey, then the match is used and announced once", func(t *testing.T) {
		f := &fakeRemoteSonar{keys: keys}
		call, _ := remoteKeyShim(t, f, "billing-service", nil, false)
		text, isErr := replyText(call(1, `{"server":"work","metricKeys":["ncloc"]}`))
		if isErr || !strings.Contains(text, "measures of com.acme:billing-service") || !strings.Contains(text, `only close match "com.acme:billing-service"`) {
			t.Errorf("first call: err=%v %q", isErr, text)
		}
		text, _ = replyText(call(2, `{"server":"work","metricKeys":["ncloc"]}`))
		if strings.Contains(text, "close match") {
			t.Errorf("note repeated: %q", text)
		}
	})

	t.Run("Given an ambiguous key, when the call fails, then the reply lists the closest keys and none is guessed", func(t *testing.T) {
		f := &fakeRemoteSonar{keys: keys}
		call, _ := remoteKeyShim(t, f, "billing", nil, false)
		text, isErr := replyText(call(1, `{"server":"work","metricKeys":["ncloc"]}`))
		if !isErr || !strings.Contains(text, `project "billing" is not on server "work"; closest keys there: com.acme:billing-ui, com.acme:billing-service`) ||
			!strings.Contains(text, "remote sync work --key <key>") {
			t.Errorf("err=%v %q", isErr, text)
		}
		f.mu.Lock()
		defer f.mu.Unlock()
		if len(f.calls) != 1 || f.calls[0] != "" {
			t.Errorf("projectKey guessed: %q", f.calls)
		}
	})

	t.Run("Given a wrong explicit projectKey, when the call fails, then the closest keys are named", func(t *testing.T) {
		f := &fakeRemoteSonar{keys: keys}
		call, _ := remoteKeyShim(t, f, "com.acme:ledger", nil, false)
		text, isErr := replyText(call(1, `{"server":"work","projectKey":"com.acme:legder","metricKeys":["ncloc"]}`))
		if !isErr || !strings.Contains(text, `"com.acme:legder" is not on server "work"; closest keys there: com.acme:ledger`) {
			t.Errorf("err=%v %q", isErr, text)
		}
	})

	t.Run("Given a key saved with remote sync --key, then tools default to it without a note", func(t *testing.T) {
		f := &fakeRemoteSonar{keys: keys}
		call, _ := remoteKeyShim(t, f, "billing", map[string]string{"billing": "com.acme:billing-ui"}, false)
		text, isErr := replyText(call(1, `{"server":"work","metricKeys":["ncloc"]}`))
		if isErr || text != "measures of com.acme:billing-ui" {
			t.Errorf("err=%v %q", isErr, text)
		}
	})

	t.Run("Given the native engine, when the call fails on an unknown key, then the reply lists the closest keys", func(t *testing.T) {
		f := &fakeRemoteSonar{keys: keys}
		call, _ := remoteKeyShim(t, f, "billing", nil, true)
		text, isErr := replyText(call(1, `{"server":"work","projectKey":"billing","metricKeys":["ncloc"]}`))
		if !isErr || !strings.Contains(text, "closest keys there: com.acme:billing-ui, com.acme:billing-service") {
			t.Errorf("err=%v %q", isErr, text)
		}
	})

	t.Run("Given the native engine and one strong match, then the match is used", func(t *testing.T) {
		f := &fakeRemoteSonar{keys: keys}
		call, _ := remoteKeyShim(t, f, "billing-service", nil, true)
		text, isErr := replyText(call(1, `{"server":"work","metricKeys":["ncloc"]}`))
		if isErr || !strings.Contains(text, "only close match") {
			t.Errorf("err=%v %q", isErr, text)
		}
	})
}

func TestRemoteProjectHintComesBeforeTheRawError(t *testing.T) {
	for _, nativeEngine := range []bool{false, true} {
		t.Run(map[bool]string{false: "proxied engine", true: "native engine"}[nativeEngine], func(t *testing.T) {
			f := &fakeRemoteSonar{keys: []string{"com.acme:ledger"}}
			call, _ := remoteKeyShim(t, f, "com.acme:ledger", nil, nativeEngine)
			text, isErr := replyText(call(1, `{"server":"work","projectKey":"nope","metricKeys":["ncloc"]}`))
			if !isErr || !strings.HasPrefix(text, `sonarless-mcp: project "nope" is not on server "work"`) || !strings.Contains(text, "404") {
				t.Errorf("err=%v %q", isErr, text)
			}
		})
	}
}

func TestRemoteNotesNeverReachTheLocalServer(t *testing.T) {
	f := &fakeRemoteSonar{keys: []string{"acme_web"}}
	s := newTestShim(t)
	srv := f.serve(t)
	local := s.local()
	local.APIURL, local.MCPURL = srv.URL, srv.URL+"/mcp"
	local.Ensure = func(context.Context) error { return nil }
	local.Token = func(context.Context, bool) (string, error) { return "t", nil }
	send, msgs := runShim(t, s)
	send(`{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_component_measures","arguments":{"projectKey":"nope"}}}`)
	text, isErr := replyText(next(t, msgs, 5*time.Second))
	if !isErr || strings.Contains(text, "closest keys") {
		t.Errorf("local failure got a remote hint: %q", text)
	}
}

func TestRemoteKeyGoneMidSession(t *testing.T) {
	t.Run("Given a key found by close match, when it is gone from the remote, then it is dropped and resolved again once", func(t *testing.T) {
		f := &fakeRemoteSonar{keys: []string{"com.acme:billing-service", "com.acme:ledger"}}
		call, _ := remoteKeyShim(t, f, "billing-service", nil, false)
		if text, isErr := replyText(call(1, `{"server":"work","metricKeys":["ncloc"]}`)); isErr || !strings.Contains(text, "measures of com.acme:billing-service") {
			t.Fatalf("first call: err=%v %q", isErr, text)
		}
		f.setKeys("org2:billing-service", "com.acme:ledger") // moved to another org
		text, isErr := replyText(call(2, `{"server":"work","metricKeys":["ncloc"]}`))
		if !isErr || !strings.Contains(text, `"com.acme:billing-service" is no longer on server "work"`) ||
			!strings.Contains(text, `only close match "org2:billing-service"`) || strings.Contains(text, "closest keys there") {
			t.Errorf("failed call: err=%v %q", isErr, text)
		}
		if text, isErr := replyText(call(3, `{"server":"work","metricKeys":["ncloc"]}`)); isErr || !strings.Contains(text, "measures of org2:billing-service") {
			t.Errorf("next call: err=%v %q", isErr, text)
		}
	})

	t.Run("Given a key found by close match, when it is gone and nothing matches now, then projectKey is no longer filled in", func(t *testing.T) {
		f := &fakeRemoteSonar{keys: []string{"com.acme:billing-service"}}
		call, _ := remoteKeyShim(t, f, "billing-service", nil, false)
		_ = call(1, `{"server":"work","metricKeys":["ncloc"]}`)
		f.setKeys("com.acme:ledger")
		text, isErr := replyText(call(2, `{"server":"work","metricKeys":["ncloc"]}`))
		if !isErr || !strings.Contains(text, `"com.acme:billing-service" is no longer on server "work"`) {
			t.Errorf("failed call: err=%v %q", isErr, text)
		}
		_ = call(3, `{"server":"work","metricKeys":["ncloc"]}`)
		f.mu.Lock()
		defer f.mu.Unlock()
		if got := f.calls[len(f.calls)-1]; got != "" {
			t.Errorf("still defaulted to %q", got)
		}
	})

	t.Run("Given a key saved with remote sync --key, when it is gone, then it is kept (the user chose it)", func(t *testing.T) {
		f := &fakeRemoteSonar{keys: []string{"com.acme:billing-ui", "com.acme:billing-service"}}
		call, _ := remoteKeyShim(t, f, "billing", map[string]string{"billing": "com.acme:billing-ui"}, false)
		_ = call(1, `{"server":"work","metricKeys":["ncloc"]}`)
		f.setKeys("com.acme:billing-service")
		text, _ := replyText(call(2, `{"server":"work","metricKeys":["ncloc"]}`))
		if strings.Contains(text, "no longer on server") {
			t.Errorf("saved key dropped: %q", text)
		}
		_ = call(3, `{"server":"work","metricKeys":["ncloc"]}`)
		f.mu.Lock()
		defer f.mu.Unlock()
		if got := f.calls[len(f.calls)-1]; got != "com.acme:billing-ui" {
			t.Errorf("saved key not used: %q", got)
		}
	})
}
