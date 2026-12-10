package mcp

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"sync"
	"testing"
	"time"
)

// fakeSonarMCP is a SonarQube (Web API and MCP endpoint) whose project
// exists; tools/list answers after listDelay. It keeps the arguments of each
// tools/call it receives.
type fakeSonarMCP struct {
	srv       *httptest.Server
	listDelay time.Duration
	mu        sync.Mutex
	calls     []map[string]any
}

func newFakeSonarMCP(t *testing.T, listDelay time.Duration) *fakeSonarMCP {
	t.Helper()
	f := &fakeSonarMCP{listDelay: listDelay}
	f.srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/api/components/show" {
			_, _ = io.WriteString(w, `{"component":{"key":"acme_web"}}`)
			return
		}
		var m message
		_ = json.NewDecoder(r.Body).Decode(&m)
		var result string
		switch m.Method {
		case "initialize":
			result = `{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake"}}`
		case "tools/list":
			time.Sleep(f.listDelay)
			result = toolsList
		case "tools/call":
			var p struct {
				Arguments map[string]any `json:"arguments"`
			}
			_ = json.Unmarshal(m.Params, &p)
			f.mu.Lock()
			f.calls = append(f.calls, p.Arguments)
			f.mu.Unlock()
			result = `{"content":[{"type":"text","text":"ok"}]}`
		default:
			w.WriteHeader(http.StatusAccepted)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"jsonrpc":"2.0","id":`+string(m.ID)+`,"result":`+result+`}`)
	}))
	t.Cleanup(f.srv.Close)
	return f
}

func TestCallRightAfterInitializeGetsTheProjectDefault(t *testing.T) {
	for _, tc := range []struct {
		name      string
		listFirst bool // the client lists the tools too, in the same burst
	}{{"no tools/list yet", false}, {"tools/list still in flight", true}} {
		t.Run(tc.name, func(t *testing.T) {
			// Given a first start (no cached tool list) with a slow tools/list
			s := newTestShim(t)
			_ = os.Remove(s.cacheFile())
			f := newFakeSonarMCP(t, 50*time.Millisecond)
			b := s.local()
			b.inject.Store(false)
			b.MCPURL, b.APIURL = f.srv.URL+"/mcp", f.srv.URL
			b.Ensure = func(context.Context) error { return nil }
			b.Token = func(context.Context, bool) (string, error) { return "t", nil }
			send, msgs := runShim(t, s)
			// When the client sends initialize and a tool call back to back
			send(`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}`)
			if tc.listFirst {
				send(`{"jsonrpc":"2.0","id":2,"method":"tools/list"}`)
			}
			send(`{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_component_measures","arguments":{}}}`)
			want := 2
			if tc.listFirst {
				want = 3
			}
			for i := 0; i < want; i++ {
				next(t, msgs, 5*time.Second)
			}
			// Then the call reaches SonarQube with the workspace's projectKey
			f.mu.Lock()
			defer f.mu.Unlock()
			if len(f.calls) != 1 || f.calls[0]["projectKey"] != "acme_web" {
				t.Errorf("call arguments %v, want projectKey acme_web", f.calls)
			}
		})
	}
}
