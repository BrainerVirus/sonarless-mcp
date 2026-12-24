package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"
)

// The drift capture runs the upstream image beside the smoke instance's
// SonarQube: sonarqube-mcp checks the server at startup and lists tools by
// its edition, so it needs a real one. The names are the smoke instance's
// (network and server_container in src/config.rs); the container's name keeps
// the instance's prefix, so cleanupInstance removes a leftover.
const (
	driftContainer = smokeInstance + "-drift"
	driftNetwork   = smokeInstance
	driftSonarURL  = "http://" + smokeInstance + "-server:9000"
)

// listFunc lists the tools of a fresh upstream server with SONARQUBE_TOOLSETS
// set to toolsets, returning serverInfo.version too.
type listFunc func(ctx context.Context, toolsets string) (string, []json.RawMessage, error)

// attributeToolsets finds the toolset of each added tool by listing each
// candidate toolset alone. projects is always on upstream, so its tools are
// subtracted from every other listing. Pure but for list.
func attributeToolsets(ctx context.Context, added, candidates []string, list listFunc) (map[string]string, error) {
	want := map[string]bool{}
	for _, n := range added {
		want[n] = true
	}
	out := map[string]string{}
	_, projTools, err := list(ctx, "projects")
	if err != nil {
		return out, fmt.Errorf("list toolset projects: %w", err)
	}
	always := map[string]bool{}
	for _, n := range namesOf(projTools) {
		always[n] = true
		if want[n] {
			out[n] = "projects"
		}
	}
	for _, ts := range candidates {
		if ts == "projects" || len(out) == len(want) {
			continue
		}
		_, tools, err := list(ctx, ts)
		if err != nil {
			return out, fmt.Errorf("list toolset %s: %w", ts, err)
		}
		for _, n := range namesOf(tools) {
			if want[n] && !always[n] && out[n] == "" {
				out[n] = ts
			}
		}
	}
	return out, nil
}

func namesOf(tools []json.RawMessage) []string {
	var out []string
	for _, raw := range tools {
		var t struct {
			Name string `json:"name"`
		}
		if json.Unmarshal(raw, &t) == nil && t.Name != "" {
			out = append(out, t.Name)
		}
	}
	return out
}

// driftOptions configures a live capture. Docker and BaseURL are for tests.
type driftOptions struct {
	Native  nativeEngine
	Home    string // the smoke instance's SONARLESS_HOME (its token file)
	Port    int    // host port of the capture container
	Image   string
	Log     io.Writer
	Docker  runner
	BaseURL string // default http://127.0.0.1:<Port>
	Wait    time.Duration
}

// driftRunArgs is the docker run of one capture container: the same HTTP
// transport and settings the java engine's shared container uses.
func driftRunArgs(image string, port int, toolsets string) []string {
	args := []string{"run", "-d", "--init", "--name", driftContainer,
		"--network", driftNetwork,
		"-p", fmt.Sprintf("127.0.0.1:%d:8080", port),
		"-e", "SONARQUBE_TRANSPORT=http",
		"-e", "SONARQUBE_HTTP_HOST=0.0.0.0",
		"-e", "SONARQUBE_URL=" + driftSonarURL,
		"-e", "SONARQUBE_LOG_TO_FILE_DISABLED=true",
	}
	if toolsets != "" {
		args = append(args, "-e", "SONARQUBE_TOOLSETS="+toolsets)
	}
	return append(args, image)
}

// pickDigest picks image's repo digest from `docker image inspect` output
// (one per line), as sha256:….
func pickDigest(image, out string) string {
	repo := image
	if i := strings.LastIndex(repo, ":"); i > strings.LastIndex(repo, "/") {
		repo = repo[:i]
	}
	for _, l := range strings.Fields(out) {
		if r, d, ok := strings.Cut(l, "@"); ok && (r == repo || strings.HasSuffix(r, "/"+repo)) {
			return d
		}
	}
	return ""
}

// captureDrift pulls the image, lists its tools for sonarless-mcp's default
// toolsets and, for tools tools.json lacks, finds their toolsets. It always
// removes its container.
func captureDrift(ctx context.Context, o driftOptions) DriftReport {
	r := DriftReport{Image: o.Image, Toolsets: o.Native.Toolsets, native: o.Native}
	if o.Docker == nil {
		o.Docker = execRunner{}
	}
	if o.BaseURL == "" {
		o.BaseURL = fmt.Sprintf("http://127.0.0.1:%d", o.Port)
	}
	if o.Wait == 0 {
		o.Wait = 2 * time.Minute
	}
	tok, err := os.ReadFile(filepath.Join(o.Home, "token"))
	if err != nil || strings.TrimSpace(string(tok)) == "" {
		r.Error = fmt.Sprintf("no SonarQube token in the smoke instance (%v)", err)
		return r
	}
	token := strings.TrimSpace(string(tok))
	docker := func(args ...string) (string, error) { return o.Docker.run("", "docker", args...) }

	fmt.Fprintf(o.Log, "drift: pull %s\n", o.Image)
	if _, err := docker("pull", "--quiet", o.Image); err != nil {
		r.Error = err.Error()
		return r
	}
	if out, err := docker("image", "inspect", "--format", `{{range .RepoDigests}}{{println .}}{{end}}`, o.Image); err == nil {
		r.Digest = pickDigest(o.Image, out)
	}
	defer docker("rm", "-f", driftContainer)

	list := func(ctx context.Context, toolsets string) (string, []json.RawMessage, error) {
		_, _ = docker("rm", "-f", driftContainer)
		fmt.Fprintf(o.Log, "drift: tools/list with SONARQUBE_TOOLSETS=%s\n", toolsets)
		if _, err := docker(driftRunArgs(o.Image, o.Port, toolsets)...); err != nil {
			return "", nil, err
		}
		if err := waitHealthy(ctx, o.BaseURL+"/health", o.Wait); err != nil {
			logs, _ := docker("logs", "--tail", "30", driftContainer)
			return "", nil, fmt.Errorf("%w\n%s", err, logs)
		}
		return listWhenUp(ctx, o.BaseURL+"/mcp", token, o.Wait)
	}

	r.Version, r.Tools, err = list(ctx, o.Native.Toolsets)
	if err != nil {
		r.Error = err.Error()
		return r
	}
	added, err := addedTools(o.Native.Tools, r.Tools)
	if err != nil {
		r.Error = err.Error()
		return r
	}
	if len(added) > 0 {
		r.ToolToolset, err = attributeToolsets(ctx, added, o.Native.toolsets(), list)
		if err != nil {
			r.Note = err.Error()
		}
	}
	fmt.Fprintf(o.Log, "drift: %s (%s) lists %d tools, %d not in tools.json\n", r.Version, r.Digest, len(r.Tools), len(added))
	return r
}

// notUpYet is what sonarqube-mcp answers between its first healthy answer and
// its MCP handler being there (since 1.35).
const notUpYet = "McpStatelessServerHandler.handleRequest("

// listWhenUp is listToolsHTTP, asked again while the server is not up yet.
func listWhenUp(ctx context.Context, url, token string, wait time.Duration) (string, []json.RawMessage, error) {
	for deadline := time.Now().Add(wait); ; {
		version, tools, err := listToolsHTTP(ctx, url, token)
		if err == nil || !strings.Contains(err.Error(), notUpYet) || time.Now().After(deadline) {
			return version, tools, err
		}
		select {
		case <-ctx.Done():
			return "", nil, ctx.Err()
		case <-time.After(500 * time.Millisecond):
		}
	}
}

// waitHealthy polls url until it answers 200.
func waitHealthy(ctx context.Context, url string, wait time.Duration) error {
	deadline := time.Now().Add(wait)
	for {
		req, _ := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
		if resp, err := http.DefaultClient.Do(req); err == nil {
			_, _ = io.Copy(io.Discard, resp.Body)
			resp.Body.Close()
			if resp.StatusCode == http.StatusOK {
				return nil
			}
		}
		if time.Now().After(deadline) {
			return fmt.Errorf("the MCP server did not answer on %s within %s", url, wait)
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(time.Second):
		}
	}
}

// listToolsHTTP speaks MCP Streamable HTTP to url: initialize, then every
// page of tools/list. It returns serverInfo.version and the tools verbatim.
func listToolsHTTP(ctx context.Context, url, token string) (string, []json.RawMessage, error) {
	session := ""
	id := 0
	call := func(method string, params any) (json.RawMessage, error) {
		id++
		body, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "id": id, "method": method, "params": params})
		res, sid, err := postRPC(ctx, url, token, session, body, id)
		if sid != "" {
			session = sid
		}
		if err != nil {
			return nil, fmt.Errorf("%s: %w", method, err)
		}
		return res, nil
	}
	res, err := call("initialize", map[string]any{
		"protocolVersion": "2025-06-18",
		"capabilities":    map[string]any{},
		"clientInfo":      map[string]any{"name": "upstream-drift", "version": "0"},
	})
	if err != nil {
		return "", nil, err
	}
	var init struct {
		ServerInfo struct {
			Version string `json:"version"`
		} `json:"serverInfo"`
	}
	_ = json.Unmarshal(res, &init)
	note, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "method": "notifications/initialized"})
	_, _, _ = postRPC(ctx, url, token, session, note, 0)

	var tools []json.RawMessage
	cursor := ""
	for page := 0; page < 50; page++ {
		params := map[string]any{}
		if cursor != "" {
			params["cursor"] = cursor
		}
		res, err := call("tools/list", params)
		if err != nil {
			return "", nil, err
		}
		var l struct {
			Tools      []json.RawMessage `json:"tools"`
			NextCursor string            `json:"nextCursor"`
		}
		if err := json.Unmarshal(res, &l); err != nil {
			return "", nil, fmt.Errorf("tools/list: %w", err)
		}
		tools = append(tools, l.Tools...)
		if cursor = l.NextCursor; cursor == "" {
			if len(tools) == 0 {
				return "", nil, fmt.Errorf("tools/list returned no tools")
			}
			return init.ServerInfo.Version, tools, nil
		}
	}
	return "", nil, fmt.Errorf("tools/list: too many pages")
}

// postRPC posts one JSON-RPC message and, for a request (id > 0), returns
// its result from a JSON or an event-stream answer, and the session id.
func postRPC(ctx context.Context, url, token, session string, body []byte, id int) (json.RawMessage, string, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, url, bytes.NewReader(body))
	if err != nil {
		return nil, "", err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json, text/event-stream")
	req.Header.Set("Authorization", "Bearer "+token)
	if session != "" {
		req.Header.Set("Mcp-Session-Id", session)
	}
	resp, err := http.DefaultClient.Do(req)
	if err != nil {
		return nil, "", err
	}
	defer resp.Body.Close()
	sid := resp.Header.Get("Mcp-Session-Id")
	data, err := io.ReadAll(io.LimitReader(resp.Body, 32<<20))
	if err != nil {
		return nil, sid, err
	}
	if id == 0 {
		return nil, sid, nil
	}
	if resp.StatusCode != http.StatusOK {
		return nil, sid, fmt.Errorf("HTTP %d: %.300s", resp.StatusCode, data)
	}
	msgs := [][]byte{data}
	if strings.HasPrefix(resp.Header.Get("Content-Type"), "text/event-stream") {
		msgs = nil
		sc := bufio.NewScanner(bytes.NewReader(data))
		sc.Buffer(make([]byte, 1<<20), 32<<20)
		for sc.Scan() {
			if d, ok := strings.CutPrefix(sc.Text(), "data:"); ok {
				msgs = append(msgs, []byte(strings.TrimSpace(d)))
			}
		}
	}
	for _, m := range msgs {
		msg, err := decodeRPC(m)
		if err != nil || msg.ID == nil || *msg.ID != id {
			continue
		}
		if msg.Error != nil {
			return nil, sid, fmt.Errorf("%d %s", msg.Error.Code, msg.Error.Message)
		}
		return msg.Result, sid, nil
	}
	return nil, sid, fmt.Errorf("no answer to request %d: %.300s", id, data)
}
