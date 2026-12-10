package main

import (
	"bufio"
	"context"
	"encoding/json"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestSmokeEnvIsIsolated(t *testing.T) {
	env := strings.Join(smokeEnv("/tmp/h", [3]int{1, 2, 3}), "\n")
	for _, want := range []string{"SONARLESS_HOME=/tmp/h", "SONARLESS_INSTANCE=upstream-smoke",
		"SONARLESS_SERVER_PORT=1", "SONARLESS_MCP_PORT=2", "SONARLESS_GATEWAY_PORT=3",
		"SONARLESS_AUTO_UPDATE=false", "SONARLESS_UPDATE_NOTICE=false"} {
		if !strings.Contains(env, want) {
			t.Errorf("smoke env lacks %s", want)
		}
	}
}

func TestWriteFixture(t *testing.T) {
	dir := t.TempDir()
	if err := writeFixture(dir); err != nil {
		t.Fatal(err)
	}
	props, err := os.ReadFile(filepath.Join(dir, "sonar-project.properties"))
	if err != nil || !strings.Contains(string(props), "sonar.projectKey="+smokeProjectKey) {
		t.Errorf("properties: %q %v", props, err)
	}
	if _, err := os.Stat(filepath.Join(dir, "main.go")); err != nil {
		t.Error(err)
	}
}

func TestOwnedBy(t *testing.T) {
	for name, want := range map[string]bool{
		"upstream-smoke": true, "upstream-smoke-server": true, "upstream-smoke-server-26.12-data": true,
		"sonarless": false, "sonarless-server": false, "upstream-smoker": false, "x-upstream-smoke": false,
	} {
		if ownedBy(smokeInstance, name) != want {
			t.Errorf("ownedBy(%q) != %v", name, want)
		}
	}
}

func TestHasQualityGate(t *testing.T) {
	if !hasQualityGate("...\n\nDone. Quality gate: OK\n  http://x\n") || hasQualityGate("ERROR: failed\n") {
		t.Error("hasQualityGate")
	}
}

func TestCountIssues(t *testing.T) {
	for _, tc := range []struct {
		in   string
		n    int
		fail bool
	}{
		{`{"content":[{"type":"text","text":"{\"issues\":[{\"key\":\"a\"},{\"key\":\"b\"}],\"paging\":{}}"}]}`, 2, false},
		{`{"structuredContent":{"issues":[{"key":"a"}]},"content":[{"type":"text","text":"x"}]}`, 1, false},
		{`{"content":[{"type":"text","text":"{\"issues\":[]}"}]}`, 0, false},
		{`{"isError":true,"content":[{"type":"text","text":"project not found"}]}`, 0, true},
		{`{"content":[{"type":"text","text":"not json"}]}`, 0, true},
	} {
		n, err := countIssues(json.RawMessage(tc.in))
		if n != tc.n || (err != nil) != tc.fail {
			t.Errorf("countIssues(%s) = %d, %v", tc.in, n, err)
		}
	}
}

func TestEncodeRPC(t *testing.T) {
	line := encodeRPC(3, "tools/list", map[string]any{})
	if !strings.HasSuffix(string(line), "\n") || strings.Count(string(line), "\n") != 1 {
		t.Fatalf("not one line: %q", line)
	}
	m, err := decodeRPC(line[:len(line)-1])
	if err != nil || m.ID == nil || *m.ID != 3 || m.Method != "tools/list" {
		t.Errorf("round trip: %+v %v", m, err)
	}
	if n := encodeRPC(0, "notifications/initialized", nil); strings.Contains(string(n), `"id"`) {
		t.Errorf("a notification has no id: %s", n)
	}
}

// fakeShim answers like sonarless-mcp mcp during a cold start: the first
// tools/list comes from a cache without the issue tool, then list_changed;
// the first search finds nothing yet.
func fakeShim(t *testing.T, in io.Reader, out io.Writer) {
	sc := bufio.NewScanner(in)
	lists, calls := 0, 0
	for sc.Scan() {
		m, err := decodeRPC(sc.Bytes())
		if err != nil {
			t.Errorf("bad request %q", sc.Text())
			return
		}
		reply := func(result string) {
			b, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "id": *m.ID, "result": json.RawMessage(result)})
			out.Write(append(b, '\n'))
		}
		switch m.Method {
		case "initialize":
			reply(`{"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":true}}}`)
		case "notifications/initialized":
		case "tools/list":
			lists++
			if lists == 1 {
				reply(`{"tools":[{"name":"sonarless_status"}]}`)
				out.Write([]byte(`{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}` + "\n"))
			} else {
				reply(`{"tools":[{"name":"sonarless_status"},{"name":"` + smokeTool + `","inputSchema":{"properties":{"projectKeys":{"type":"array"}}}}]}`)
			}
		case "tools/call":
			calls++
			args, _ := json.Marshal(m.Params)
			if !strings.Contains(string(args), `"projectKeys":["`+smokeProjectKey+`"]`) {
				t.Errorf("search not scoped to the fixture: %s", args)
			}
			if calls == 1 {
				reply(`{"content":[{"type":"text","text":"{\"issues\":[]}"}]}`)
			} else {
				reply(`{"content":[{"type":"text","text":"{\"issues\":[{\"key\":\"a\"},{\"key\":\"b\"},{\"key\":\"c\"}]}"}]}`)
			}
		}
	}
}

func TestMCPSessionWaitsForColdStart(t *testing.T) {
	cr, cw := io.Pipe() // client -> shim
	sr, sw := io.Pipe() // shim -> client
	go func() { fakeShim(t, cr, sw); sw.Close() }()
	s := newMCPSession(cw, sr)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	n, err := s.exercise(ctx, time.Millisecond)
	cw.Close()
	if err != nil || n != 3 || !s.listChanged {
		t.Errorf("exercise = %d, %v (listChanged %v)", n, err, s.listChanged)
	}
}

func TestMCPSessionTimesOut(t *testing.T) {
	cr, cw := io.Pipe()
	sr, sw := io.Pipe()
	go func() {
		// Never lists the tool.
		sc := bufio.NewScanner(cr)
		for sc.Scan() {
			m, _ := decodeRPC(sc.Bytes())
			if m.ID != nil {
				b, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "id": *m.ID, "result": map[string]any{"tools": []any{}}})
				sw.Write(append(b, '\n'))
			}
		}
		sw.Close()
	}()
	s := newMCPSession(cw, sr)
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	if _, err := s.exercise(ctx, time.Millisecond); err == nil {
		t.Error("exercise must fail when the tool never appears")
	}
	cw.Close()
}

func TestSearchArgs(t *testing.T) {
	for _, tc := range []struct{ schema, want string }{
		{`{"properties":{"projectKeys":{},"files":{}}}`, "projectKeys"},
		{`{"properties":{"projects":{}}}`, "projects"},
		{`{"properties":{"files":{}}}`, ""},
	} {
		res := json.RawMessage(`{"tools":[{"name":"` + smokeTool + `","inputSchema":` + tc.schema + `}]}`)
		args, err := searchArgs(res)
		if tc.want == "" {
			if err == nil {
				t.Errorf("%s: want an error", tc.schema)
			}
			continue
		}
		if err != nil || len(args) != 1 || args[tc.want] == nil {
			t.Errorf("%s: args %v, %v", tc.schema, args, err)
		}
	}
	if _, err := searchArgs(json.RawMessage(`{"tools":[]}`)); err == nil {
		t.Error("an unlisted tool must fail")
	}
}

func TestMCPSessionFailsFastOnToolError(t *testing.T) {
	cr, cw := io.Pipe()
	sr, sw := io.Pipe()
	go func() {
		sc := bufio.NewScanner(cr)
		for sc.Scan() {
			m, _ := decodeRPC(sc.Bytes())
			if m.ID == nil {
				continue
			}
			result := `{}`
			switch m.Method {
			case "tools/list":
				result = `{"tools":[{"name":"` + smokeTool + `","inputSchema":{"properties":{"projects":{}}}}]}`
			case "tools/call":
				result = `{"isError":true,"content":[{"type":"text","text":"input validation failed"}]}`
			}
			b, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "id": *m.ID, "result": json.RawMessage(result)})
			sw.Write(append(b, '\n'))
		}
		sw.Close()
	}()
	s := newMCPSession(cw, sr)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	_, err := s.exercise(ctx, time.Hour)
	cw.Close()
	if err == nil || !strings.Contains(err.Error(), "input validation failed") {
		t.Errorf("exercise = %v, want the tool error at once", err)
	}
}
