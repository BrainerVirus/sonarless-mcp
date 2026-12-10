package mcp

import (
	"bufio"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/mcp/native"
)

// With the native engine the shim answers in-process: no MCP URL, the
// workspace's projectKey still defaulted, a rejected token refreshed.
func TestShimWithNativeEngine(t *testing.T) {
	var mu sync.Mutex
	var seen []string
	sonarAPI := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		seen = append(seen, r.URL.Path+"?"+r.URL.RawQuery+" "+r.Header.Get("Authorization"))
		mu.Unlock()
		if r.Header.Get("Authorization") == "Bearer old" && r.URL.Path != "/api/components/show" { // e.g. revoked since boot
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		switch r.URL.Path {
		case "/api/components/show": // the workspace's project exists here
			_, _ = io.WriteString(w, `{"component":{"key":"acme_web"}}`)
		case "/api/measures/component":
			_, _ = io.WriteString(w, `{"component":{"key":"acme_web","name":"Acme","qualifier":"TRK","measures":[{"metric":"ncloc","value":"7"}]}}`)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer sonarAPI.Close()

	s := newTestShim(t)
	s.store("tools/list", nil) // nothing cached: the engine's own list is used
	tokens := []string{"old", "new"}
	local := &Backend{Name: "local", About: "the local SonarQube", APIURL: sonarAPI.URL,
		Engine: &native.Engine{BaseURL: sonarAPI.URL, Version: "test"},
		Ensure: func(context.Context) error { return nil },
		Token: func(_ context.Context, force bool) (string, error) {
			if force {
				return tokens[1], nil
			}
			return tokens[0], nil
		}}
	s.Backends = []*Backend{local}

	inR, inW := io.Pipe()
	outR, outW := io.Pipe()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	done := make(chan error, 1)
	go func() { done <- s.Run(ctx, inR, outW) }()
	replies := bufio.NewScanner(outR)
	replies.Buffer(make([]byte, 1<<20), 1<<22)
	send := func(line string) map[string]any {
		t.Helper()
		if _, err := io.WriteString(inW, line+"\n"); err != nil {
			t.Fatal(err)
		}
		deadline := time.After(5 * time.Second)
		got := make(chan map[string]any, 1)
		go func() {
			for replies.Scan() {
				var m map[string]any
				_ = json.Unmarshal(replies.Bytes(), &m)
				if m["id"] != nil {
					got <- m
					return
				}
			}
		}()
		select {
		case m := <-got:
			return m
		case <-deadline:
			t.Fatalf("no reply to %s", line)
		}
		return nil
	}

	init := send(`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}`)
	instr, _ := init["result"].(map[string]any)["instructions"].(string)
	if !strings.Contains(instr, `This workspace is SonarQube project "acme_web"`) {
		t.Errorf("initialize instructions = %q", instr)
	}
	list := send(`{"jsonrpc":"2.0","id":2,"method":"tools/list"}`)
	b, _ := json.Marshal(list["result"])
	if n := strings.Count(string(b), `"inputSchema"`); n != 17 {
		t.Errorf("tools/list has %d tools, want 17", n)
	}
	if !strings.Contains(string(b), `Defaults to this workspace's project \"acme_web\"`) {
		t.Error("projectKey not documented as defaulted")
	}

	res := send(`{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_component_measures","arguments":{"metricKeys":["ncloc"]}}}`)
	b, _ = json.Marshal(res["result"])
	if !strings.Contains(string(b), `\"value\":\"7\"`) || strings.Contains(string(b), `"isError":true`) {
		t.Errorf("tools/call = %s", b)
	}
	mu.Lock()
	var measures []string
	for _, q := range seen {
		if strings.HasPrefix(q, "/api/measures/component?") {
			measures = append(measures, q)
		}
	}
	mu.Unlock()
	want := []string{
		"/api/measures/component?component=acme_web&metricKeys=ncloc&additionalFields=metrics Bearer old",
		"/api/measures/component?component=acme_web&metricKeys=ncloc&additionalFields=metrics Bearer new",
	}
	if strings.Join(measures, "\n") != strings.Join(want, "\n") {
		t.Errorf("measure requests:\n%s\nwant (projectKey defaulted, resent once with a fresh token):\n%s", strings.Join(measures, "\n"), strings.Join(want, "\n"))
	}
	_ = inW.Close()
	select {
	case err := <-done:
		if err != nil {
			t.Error(err)
		}
	case <-time.After(5 * time.Second):
		t.Error("shim did not stop")
	}
}
