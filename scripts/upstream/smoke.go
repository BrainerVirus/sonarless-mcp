package main

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
)

// The smoke test's isolated instance: its own name, home and ports, so it
// never touches a real install (AGENTS.md: live checks against Docker).
const (
	smokeInstance   = "upstream-smoke"
	smokeProjectKey = "upstream-smoke-fixture"
	smokeTool       = "search_sonar_issues_in_projects"
)

// SmokeResult is what `smoke --report` writes and `publish` reads.
type SmokeResult struct {
	Passed    bool   `json:"passed"`
	Error     string `json:"error,omitempty"`
	SonarQube string `json:"sonarqube"`
	Scanner   string `json:"scanner"`
	MCPImage  string `json:"mcpImage"`
	Issues    int    `json:"issues"`
}

// smokeEnv is the environment of every sonarless-mcp the smoke test runs.
func smokeEnv(home string, ports [3]int) []string {
	return []string{
		"SONARLESS_HOME=" + home,
		"SONARLESS_INSTANCE=" + smokeInstance,
		fmt.Sprintf("SONARLESS_SERVER_PORT=%d", ports[0]),
		fmt.Sprintf("SONARLESS_MCP_PORT=%d", ports[1]),
		fmt.Sprintf("SONARLESS_GATEWAY_PORT=%d", ports[2]),
		"SONARLESS_AUTO_UPDATE=false",
		"SONARLESS_UPDATE_NOTICE=false",
		"SONARLESS_IDLE_TIMEOUT=0",
	}
}

// writeFixture writes a tiny Go project with obvious issues and a fixed key.
func writeFixture(dir string) error {
	files := map[string]string{
		"sonar-project.properties": "sonar.projectKey=" + smokeProjectKey + "\n" +
			"sonar.projectName=upstream smoke fixture\nsonar.sources=.\n",
		"go.mod": "module example.com/fixture\n\ngo 1.22\n",
		"main.go": `package main

import "fmt"

// TODO: this fixture exists to carry issues for the smoke test.

func unused() {
}

func main() {
	x := 1
	if x == 1 {
		fmt.Println("one")
	} else if x == 1 {
		fmt.Println("one")
	}
}
`,
	}
	for name, body := range files {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(body), 0o644); err != nil {
			return err
		}
	}
	return nil
}

// hasQualityGate checks scan output for the line scan prints when it is done.
func hasQualityGate(out string) bool {
	for _, l := range strings.Split(out, "\n") {
		if strings.Contains(l, "Quality gate:") {
			return true
		}
	}
	return false
}

// rpcMessage is one JSON-RPC message (request, response or notification).
type rpcMessage struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      *int            `json:"id,omitempty"`
	Method  string          `json:"method,omitempty"`
	Params  any             `json:"params,omitempty"`
	Result  json.RawMessage `json:"result,omitempty"`
	Error   *struct {
		Code    int    `json:"code"`
		Message string `json:"message"`
	} `json:"error,omitempty"`
}

// encodeRPC frames one message for the stdio transport: a JSON line.
func encodeRPC(id int, method string, params any) []byte {
	m := rpcMessage{JSONRPC: "2.0", Method: method, Params: params}
	if id > 0 {
		m.ID = &id
	}
	b, _ := json.Marshal(m)
	return append(b, '\n')
}

func decodeRPC(line []byte) (rpcMessage, error) {
	var m rpcMessage
	err := json.Unmarshal(line, &m)
	return m, err
}

// toolNames lists the tool names in a tools/list result.
func toolNames(result json.RawMessage) []string {
	var out []string
	for _, t := range listedTools(result) {
		out = append(out, t.Name)
	}
	return out
}

type listedTool struct {
	Name        string `json:"name"`
	InputSchema struct {
		Properties map[string]json.RawMessage `json:"properties"`
	} `json:"inputSchema"`
}

func listedTools(result json.RawMessage) []listedTool {
	var r struct {
		Tools []listedTool `json:"tools"`
	}
	_ = json.Unmarshal(result, &r)
	return r.Tools
}

// searchArgs scopes the issue search to the fixture with whichever argument
// the listed schema has: projectKeys (MCP server 1.34+) or projects (older).
func searchArgs(result json.RawMessage) (map[string]any, error) {
	for _, t := range listedTools(result) {
		if t.Name != smokeTool {
			continue
		}
		for _, p := range []string{"projectKeys", "projects"} {
			if _, ok := t.InputSchema.Properties[p]; ok {
				return map[string]any{p: []string{smokeProjectKey}}, nil
			}
		}
		return nil, fmt.Errorf("%s takes neither projectKeys nor projects", smokeTool)
	}
	return nil, fmt.Errorf("%s is not listed", smokeTool)
}

// countIssues counts the issues in a tools/call result of
// search_sonar_issues_in_projects: structuredContent or a JSON text block.
func countIssues(result json.RawMessage) (int, error) {
	var r struct {
		IsError           bool            `json:"isError"`
		StructuredContent json.RawMessage `json:"structuredContent"`
		Content           []struct {
			Type string `json:"type"`
			Text string `json:"text"`
		} `json:"content"`
	}
	if err := json.Unmarshal(result, &r); err != nil {
		return 0, err
	}
	var texts []string
	for _, c := range r.Content {
		texts = append(texts, c.Text)
	}
	if r.IsError {
		return 0, fmt.Errorf("tool error: %s", strings.Join(texts, " "))
	}
	candidates := append([]string{string(r.StructuredContent)}, texts...)
	for _, c := range candidates {
		var v struct {
			Issues []json.RawMessage `json:"issues"`
		}
		if json.Unmarshal([]byte(c), &v) == nil && v.Issues != nil {
			return len(v.Issues), nil
		}
	}
	return 0, fmt.Errorf("no issues list in the result: %.300s", strings.Join(texts, " "))
}

// mcpSession speaks JSON-RPC over a child's stdin/stdout.
type mcpSession struct {
	w      io.Writer
	msgs   chan rpcMessage
	nextID int
	// listChanged is set when the server announced tools/list_changed.
	listChanged bool
}

func newMCPSession(w io.Writer, r io.Reader) *mcpSession {
	s := &mcpSession{w: w, msgs: make(chan rpcMessage, 64)}
	go func() {
		sc := bufio.NewScanner(r)
		sc.Buffer(make([]byte, 1<<20), 16<<20)
		for sc.Scan() {
			if m, err := decodeRPC(sc.Bytes()); err == nil {
				s.msgs <- m
			}
		}
		close(s.msgs)
	}()
	return s
}

func (s *mcpSession) notify(method string, params any) error {
	_, err := s.w.Write(encodeRPC(0, method, params))
	return err
}

// call sends a request and waits for its response, noting notifications.
func (s *mcpSession) call(ctx context.Context, method string, params any) (json.RawMessage, error) {
	s.nextID++
	id := s.nextID
	if _, err := s.w.Write(encodeRPC(id, method, params)); err != nil {
		return nil, err
	}
	for {
		select {
		case <-ctx.Done():
			return nil, fmt.Errorf("%s: %w", method, ctx.Err())
		case m, ok := <-s.msgs:
			if !ok {
				return nil, fmt.Errorf("%s: the MCP server closed stdout", method)
			}
			if m.Method == "notifications/tools/list_changed" {
				s.listChanged = true
			}
			if m.ID == nil || *m.ID != id || m.Method != "" {
				continue
			}
			if m.Error != nil {
				return nil, fmt.Errorf("%s: %d %s", method, m.Error.Code, m.Error.Message)
			}
			return m.Result, nil
		}
	}
}

// exercise runs the MCP checks: initialize, tools/list until the issue tool
// is listed (a cold start may answer from cache first and announce the rest
// with tools/list_changed), then a search that must find the fixture's issues.
func (s *mcpSession) exercise(ctx context.Context, poll time.Duration) (int, error) {
	if _, err := s.call(ctx, "initialize", map[string]any{
		"protocolVersion": "2025-06-18",
		"capabilities":    map[string]any{},
		"clientInfo":      map[string]any{"name": "upstream-smoke", "version": "0"},
	}); err != nil {
		return 0, err
	}
	if err := s.notify("notifications/initialized", nil); err != nil {
		return 0, err
	}
	var args map[string]any
	for {
		res, err := s.call(ctx, "tools/list", map[string]any{})
		if err != nil {
			return 0, err
		}
		names := toolNames(res)
		if contains(names, smokeTool) {
			if args, err = searchArgs(res); err != nil {
				return 0, err
			}
			break
		}
		select {
		case <-ctx.Done():
			return 0, fmt.Errorf("tools/list never listed %s (got %d tools)", smokeTool, len(names))
		case <-time.After(poll):
		}
	}
	// A tool error fails at once; an empty result is retried a few times,
	// as the search index may trail the finished analysis.
	for attempt := 1; ; attempt++ {
		res, err := s.call(ctx, "tools/call", map[string]any{"name": smokeTool, "arguments": args})
		if err != nil {
			return 0, err
		}
		n, err := countIssues(res)
		if err != nil {
			return 0, fmt.Errorf("%s: %w", smokeTool, err)
		}
		if n > 0 {
			return n, nil
		}
		if attempt == maxSearchAttempts {
			return 0, fmt.Errorf("%s found no issues in the fixture after %d attempts", smokeTool, attempt)
		}
		select {
		case <-ctx.Done():
			return 0, fmt.Errorf("%s: %w", smokeTool, ctx.Err())
		case <-time.After(poll):
		}
	}
}

// maxSearchAttempts bounds the retries of an empty issue search.
const maxSearchAttempts = 12

func contains(list []string, s string) bool {
	for _, v := range list {
		if v == s {
			return true
		}
	}
	return false
}

// smokeOptions configures a live smoke run.
type smokeOptions struct {
	Binary  string
	Ports   [3]int
	Timeout time.Duration
	Log     io.Writer
	// Drift, when set, receives the upstream tools/list captured against the
	// instance's SonarQube once the smoke test passed (captureDrift).
	Drift     *DriftReport
	DriftPort int
}

// runSmoke runs the live smoke test and always cleans up its instance.
func runSmoke(ctx context.Context, o smokeOptions) SmokeResult {
	res := SmokeResult{
		SonarQube: os.Getenv("SONARLESS_SONARQUBE_VERSION"),
		Scanner:   os.Getenv("SONARLESS_SCANNER_IMAGE"),
		MCPImage:  os.Getenv("SONARLESS_MCP_IMAGE"),
	}
	if res.MCPImage == "" {
		res.MCPImage = "sonarsource/sonarqube-mcp:latest"
	}
	home, err := os.MkdirTemp("", "upstream-smoke-")
	if err != nil {
		res.Error = err.Error()
		return res
	}
	defer os.RemoveAll(home)
	env := smokeEnv(home, o.Ports)
	defer cleanupInstance(o.Binary, env, o.Log)

	fixture := filepath.Join(home, "fixture")
	if err := os.MkdirAll(fixture, 0o755); err != nil {
		res.Error = err.Error()
		return res
	}
	if err := writeFixture(fixture); err != nil {
		res.Error = err.Error()
		return res
	}
	ctx, cancel := context.WithTimeout(ctx, o.Timeout)
	defer cancel()

	fmt.Fprintf(o.Log, "smoke: scan %s (SonarQube %q, scanner %q)\n", fixture, res.SonarQube, res.Scanner)
	scan := exec.CommandContext(ctx, o.Binary, "scan", fixture)
	scan.Env = append(os.Environ(), env...)
	out, err := scan.CombinedOutput()
	o.Log.Write(out)
	if err != nil {
		res.Error = fmt.Sprintf("scan failed: %v", err)
		return res
	}
	if !hasQualityGate(string(out)) {
		res.Error = "scan printed no \"Quality gate:\" line"
		return res
	}

	fmt.Fprintln(o.Log, "smoke: MCP over stdio")
	mcp := exec.CommandContext(ctx, o.Binary, "mcp", fixture)
	mcp.Env = append(os.Environ(), env...)
	mcp.Stderr = o.Log
	stdin, err := mcp.StdinPipe()
	if err != nil {
		res.Error = err.Error()
		return res
	}
	stdout, err := mcp.StdoutPipe()
	if err != nil {
		res.Error = err.Error()
		return res
	}
	if err := mcp.Start(); err != nil {
		res.Error = err.Error()
		return res
	}
	n, err := newMCPSession(stdin, stdout).exercise(ctx, 5*time.Second)
	stdin.Close()
	_ = mcp.Process.Kill()
	_ = mcp.Wait()
	if err != nil {
		res.Error = "mcp: " + err.Error()
		return res
	}
	res.Issues = n
	res.Passed = true
	fmt.Fprintf(o.Log, "smoke: passed (%d issues)\n", n)
	if o.Drift != nil {
		*o.Drift = captureDrift(ctx, driftOptions{Native: o.Drift.native, Home: home, Port: o.DriftPort, Image: res.MCPImage, Log: o.Log})
	}
	return res
}

// ownedBy reports whether a docker object name belongs to the smoke instance.
func ownedBy(instance, name string) bool {
	return name == instance || strings.HasPrefix(name, instance+"-")
}

// cleanupInstance stops the smoke instance and removes its containers,
// volumes and network, matched by name so nothing else is touched.
func cleanupInstance(binary string, env []string, log io.Writer) {
	stop := exec.Command(binary, "stop", "--all")
	stop.Env = append(os.Environ(), env...)
	stop.Stdout, stop.Stderr = log, log
	_ = stop.Run()
	for _, kind := range []struct{ list, rm []string }{
		{[]string{"ps", "-a", "--format", "{{.Names}}"}, []string{"rm", "-f", "-v"}},
		{[]string{"volume", "ls", "--format", "{{.Name}}"}, []string{"volume", "rm", "-f"}},
		{[]string{"network", "ls", "--format", "{{.Name}}"}, []string{"network", "rm"}},
	} {
		out, err := exec.Command("docker", kind.list...).Output()
		if err != nil {
			fmt.Fprintf(log, "cleanup: docker %s: %v\n", strings.Join(kind.list, " "), err)
			continue
		}
		var names []string
		for _, n := range strings.Fields(string(out)) {
			if ownedBy(smokeInstance, n) {
				names = append(names, n)
			}
		}
		if len(names) == 0 {
			continue
		}
		cmd := exec.Command("docker", append(kind.rm, names...)...)
		cmd.Stdout, cmd.Stderr = log, log
		if err := cmd.Run(); err != nil {
			fmt.Fprintf(log, "cleanup: docker %s: %v\n", strings.Join(kind.rm, " "), err)
		}
	}
}
