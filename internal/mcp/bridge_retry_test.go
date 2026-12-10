package mcp

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
)

// annotatedTools is a tools/list with the read-only hints the SonarQube MCP
// server sends: the shim decides from them which calls it may send again.
const annotatedTools = `{"tools":[
 {"name":"get_component_measures","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object","properties":{"projectKey":{"type":"string"}}}},
 {"name":"change_sonar_issue_status","annotations":{"readOnlyHint":false},"inputSchema":{"type":"object","properties":{"key":{"type":"string"},"status":{"type":"string"}}}},
 {"name":"show_rule","inputSchema":{"type":"object","properties":{"key":{"type":"string"}}}}
]}`

// droppingBridge is a fake MCP bridge (the container in front of a remote)
// that resets the first `drops` connections mid-request, as a container that
// crashed or restarted does, and answers the rest. It counts the requests it
// saw per tool, and the shim's restarts of the bridge.
type droppingBridge struct {
	srv      *httptest.Server
	drops    atomic.Int32
	restarts atomic.Int32
	mu       sync.Mutex
	seen     map[string]int
}

func newDroppingBridge(t *testing.T, drops int32) *droppingBridge {
	t.Helper()
	d := &droppingBridge{seen: map[string]int{}}
	d.drops.Store(drops)
	d.srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var m message
		body, _ := io.ReadAll(r.Body)
		_ = json.Unmarshal(body, &m)
		var p struct{ Name string }
		_ = json.Unmarshal(m.Params, &p)
		d.mu.Lock()
		d.seen[p.Name]++
		d.mu.Unlock()
		if d.drops.Add(-1) >= 0 {
			// The request arrived (it may have run), then the connection dies.
			conn, _, err := w.(http.Hijacker).Hijack()
			if err == nil {
				_ = conn.Close()
			}
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"jsonrpc":"2.0","id":`+string(m.ID)+`,"result":{"content":[{"type":"text","text":"answered"}]}}`)
	}))
	t.Cleanup(d.srv.Close)
	return d
}

func (d *droppingBridge) count(tool string) int {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.seen[tool]
}

// remoteBehindBridge configures a shim whose remote "work" is reached through d.
func remoteBehindBridge(t *testing.T, d *droppingBridge) *Shim {
	t.Helper()
	s := newTestShim(t)
	s.store("tools/list", json.RawMessage(annotatedTools))
	s.http = &http.Client{}
	s.booted = make(chan struct{})
	close(s.booted)
	work := &Backend{Name: "work", About: "remote CI server", MCPURL: d.srv.URL, Remote: true,
		Ensure: func(context.Context) error { d.restarts.Add(1); return nil },
		Token:  func(context.Context, bool) (string, error) { return "t", nil }}
	work.ready.Store(true)
	work.token.Store("t")
	s.Backends = append(s.Backends, work)
	return s
}

func callTool(t *testing.T, s *Shim, b *Backend, tool string) (answer string, isError bool) {
	t.Helper()
	msg := message{JSONRPC: "2.0", ID: json.RawMessage("1"), Method: "tools/call",
		Params: json.RawMessage(`{"name":"` + tool + `","arguments":{}}`)}
	replies, err := s.forward(context.Background(), b, msg)
	if err != nil {
		return err.Error(), true
	}
	if len(replies) != 1 {
		t.Fatalf("replies = %+v", replies)
	}
	return string(replies[0].Result), false
}

func TestReadOnlyCallIsResentOnceWhenTheRemoteBridgeDropsTheConnection(t *testing.T) {
	// Given a remote bridge that resets the first connection
	d := newDroppingBridge(t, 1)
	s := remoteBehindBridge(t, d)
	// When the agent calls a read-only tool on that remote
	got, isErr := callTool(t, s, s.backend("work"), "get_component_measures")
	// Then the shim restarts the bridge, sends the call again, and answers it
	if isErr || !strings.Contains(got, "answered") {
		t.Fatalf("call failed: %s", got)
	}
	if n := d.count("get_component_measures"); n != 2 {
		t.Errorf("bridge saw the call %d times, want 2 (the dropped one and one resend)", n)
	}
	if n := d.restarts.Load(); n != 1 {
		t.Errorf("bridge restarted %d times, want 1", n)
	}
}

func TestReadOnlyCallIsResentOnlyOnceWhenTheBridgeKeepsDropping(t *testing.T) {
	// Given a remote bridge that resets every connection
	d := newDroppingBridge(t, 1000)
	s := remoteBehindBridge(t, d)
	// When the agent calls a read-only tool on that remote
	got, isErr := callTool(t, s, s.backend("work"), "get_component_measures")
	// Then the call is sent twice at most, and the error says what happened
	// and how to check the bridge and the remote
	if !isErr {
		t.Fatalf("answered although every connection dropped: %s", got)
	}
	if n := d.count("get_component_measures"); n != 2 {
		t.Errorf("bridge saw the call %d times, want 2", n)
	}
	for _, want := range []string{"work", "dropped the connection", "sonarless-mcp status", "sonarless-mcp remote list", `server "local"`} {
		if !strings.Contains(got, want) {
			t.Errorf("error %q does not mention %q", got, want)
		}
	}
}

func TestCallThatChangesDataIsNotResentWhenTheBridgeDropsTheConnection(t *testing.T) {
	// Given a remote bridge that resets the first connection
	d := newDroppingBridge(t, 1)
	s := remoteBehindBridge(t, d)
	for _, tool := range []string{"change_sonar_issue_status", "show_rule"} { // writes, and tools without a read-only hint
		t.Run(tool, func(t *testing.T) {
			d.drops.Store(1)
			before := d.count(tool)
			// When the agent calls a tool that is not known to be read-only
			got, isErr := callTool(t, s, s.backend("work"), tool)
			// Then the call is not sent again (it may have been applied), and
			// the error says so
			if !isErr {
				t.Fatalf("answered: %s", got)
			}
			if n := d.count(tool) - before; n != 1 {
				t.Errorf("bridge saw the call %d times, want 1", n)
			}
			if !strings.Contains(got, "may or may not have been applied") || !strings.Contains(got, "sonarless-mcp status") {
				t.Errorf("error = %q", got)
			}
		})
	}
}

func TestToolsListIsResentOnceWhenTheBridgeDropsTheConnection(t *testing.T) {
	// Given a bridge that resets the first connection
	d := newDroppingBridge(t, 1)
	s := remoteBehindBridge(t, d)
	// When the shim lists the tools (it changes nothing on the server)
	replies, err := s.forward(context.Background(), s.backend("work"),
		message{JSONRPC: "2.0", ID: json.RawMessage("2"), Method: "tools/list"})
	// Then it is sent again after the restart and answered
	if err != nil || len(replies) != 1 {
		t.Fatalf("replies %v, err %v", replies, err)
	}
	if n := d.restarts.Load(); n != 1 {
		t.Errorf("bridge restarted %d times, want 1", n)
	}
}
