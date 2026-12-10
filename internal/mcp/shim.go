package mcp

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/idle"
	"github.com/BrainerVirus/sonarless-mcp/internal/project"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// cacheWait is how long initialize/tools/list wait for a cold start before
// answering from cache; MCP clients often give up on servers after ~30s.
const cacheWait = 3 * time.Second

// statelessWait is cacheWait for HTTP clients, which can not be told later
// that the tool list changed; it stays under Codex's 10s startup timeout.
var statelessWait = 8 * time.Second

// Backend is one SonarQube server reachable through its own shared MCP
// container: the local server, or a configured remote one.
type Backend struct {
	Name   string // "local" or the remote's name; the agent passes it as `server`
	About  string // one line for the agent, e.g. "remote CI server (branch develop)"
	APIURL string // SonarQube base URL from the host, for project lookups
	MCPURL string
	Branch string // default for tools that take a branch ("" = server's main branch)
	// Ensure starts whatever the backend needs (containers); cheap when up.
	Ensure func(ctx context.Context) error
	// Token returns a valid token; force means the last one was rejected.
	Token func(ctx context.Context, force bool) (string, error)
	// Remote backends are optional: probed before use, never on the startup path.
	Remote bool
	// Engine, when set, answers the MCP requests in this process (the native
	// engine) instead of an HTTP POST to MCPURL.
	Engine http.Handler
	// KeyMap maps a workspace's detected project key to its key on this
	// (remote) server, as saved by `remote sync --key`.
	KeyMap map[string]string

	probeMu  sync.Mutex
	probedAt time.Time
	probeErr error

	mu      sync.Mutex // serializes boot
	ready   atomic.Bool
	token   atomic.Value // string
	inject  atomic.Bool  // the workspace's project exists here: default projectKey to it
	checked atomic.Int64 // unix nanos of the last project check (re-checked while not found)
	key     atomic.Value // string: the workspace project's key here, when it differs from the detected one
	found   atomic.Value // string: how key was found (remote.Found*)
	note    atomic.Value // string: said once with the next tool result (e.g. a key picked by closest match)
}

// probeTTL caches reachability so an offline remote (VPN down) costs one
// quick check per window instead of a hang per call.
const probeTTL = 30 * time.Second

// reachable checks that a remote server answers, with a short timeout.
func (b *Backend) reachable(ctx context.Context) error {
	b.probeMu.Lock()
	defer b.probeMu.Unlock()
	if time.Since(b.probedAt) < probeTTL {
		return b.probeErr
	}
	pctx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	_, err := sonar.NewToken(b.APIURL, "").Status(pctx)
	if err != nil {
		var apiErr *sonar.APIError
		if errors.As(err, &apiErr) {
			err = nil // it answered; auth is checked separately
		} else {
			err = fmt.Errorf("server %q (%s) is unreachable right now (VPN or network down?); the local server still works", b.Name, b.APIURL)
		}
	}
	b.probedAt, b.probeErr = time.Now(), err
	return err
}

func (b *Backend) currentToken() string {
	t, _ := b.token.Load().(string)
	return t
}

// boot makes the backend usable: containers up, token loaded, project known.
func (b *Backend) boot(ctx context.Context, p *project.Project) error {
	b.mu.Lock()
	defer b.mu.Unlock()
	if err := b.Ensure(ctx); err != nil {
		return err
	}
	if b.currentToken() == "" {
		if err := b.refresh(ctx, false); err != nil {
			return err
		}
	}
	b.checkProject(ctx, p, true)
	b.ready.Store(true)
	return nil
}

// projectRecheck is how often a project not found on a server is looked up
// again (it may have been scanned since, e.g. by sonarless_scan).
const projectRecheck = 15 * time.Second

// checkProject decides whether projectKey defaults to the workspace's project
// on this server. Callers hold b.mu (or accept a benign duplicate check).
func (b *Backend) checkProject(ctx context.Context, p *project.Project, force bool) {
	every := projectRecheck
	if b.Remote {
		every = remoteRecheck
	}
	if p == nil || b.inject.Load() || (!force && time.Since(time.Unix(0, b.checked.Load())) < every) {
		return
	}
	if b.Remote {
		b.resolveProject(ctx, p)
		return
	}
	err := sonar.NewToken(b.APIURL, b.currentToken()).Do(ctx, http.MethodGet, "/api/components/show",
		map[string][]string{"component": {p.Key}}, nil)
	b.inject.Store(err == nil)
	b.checked.Store(time.Now().UnixNano())
}

func (b *Backend) refresh(ctx context.Context, force bool) error {
	t, err := b.Token(ctx, force)
	if err != nil {
		return fmt.Errorf("%s SonarQube token: %w", b.Name, err)
	}
	b.token.Store(t)
	return nil
}

// Shim bridges a client's stdio to the shared HTTP MCP servers. It boots
// them on demand, keeps tokens fresh, defaults projectKey (and a remote's
// branch) for the workspace, and routes each tool call to the server the
// agent picks with the extra `server` argument.
type Shim struct {
	Cfg      *config.Config
	Backends []*Backend  // [0] is the default (local)
	Local    []LocalTool // sonarless-mcp's own tools, answered by the shim
	Project  *project.Project
	Log      io.Writer
	// Stateless: served over HTTP by the gateway, with no stream to push
	// tools/list_changed on; a cold start waits longer before answering degraded.
	Stateless bool
	// AskWorkspace: the client sent no workspace (a gateway session without
	// the workspace header, e.g. VS Code's Copilot harness), so every tool
	// takes a `workspace` argument the gateway routes on (see WorkspaceArg).
	AskWorkspace bool
	// notify receives server-initiated messages (tools/list_changed) when there
	// is no stdout: the gateway forwards them on its GET event streams.
	notify func(message)
	// Reload rebuilds the backends ([0] local) after remotes.json or a remote's
	// token file changed, so a remote added, updated or removed (or a new
	// token) reaches this session on its next request. nil keeps the backends
	// the shim started with.
	Reload func() ([]*Backend, error)

	backendsMu sync.RWMutex // guards Backends once the shim runs
	remotesMu  sync.Mutex   // serializes reloads
	remotesSig string       // remotes.json as last seen (size and mtime)
	// remotesRetry, after a failed reload, is when the same files are tried
	// again; zero once a reload succeeded.
	remotesRetry time.Time

	http         *http.Client
	out          io.Writer
	outMu        sync.Mutex
	booted       chan struct{} // closed after the default backend's first boot attempt
	bootErr      error         // read only after booted is closed
	degradedSent atomic.Bool   // answered initialize/tools/list without SonarQube's tools
	touchMu      sync.Mutex
	lastTouch    time.Time
	schemasMu    sync.Mutex // one tools/list at a time for calls with unknown schemas
	schemasAt    time.Time  // when that list was last fetched (guarded by schemasMu)
}

type message struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id,omitempty"`
	Method  string          `json:"method,omitempty"`
	Params  json.RawMessage `json:"params,omitempty"`
	Result  json.RawMessage `json:"result,omitempty"`
	Error   *rpcError       `json:"error,omitempty"`
}

type rpcError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

func (m *message) isRequest() bool { return m.Method != "" && len(m.ID) > 0 && string(m.ID) != "null" }

func (s *Shim) local() *Backend { return s.backends()[0] }

// backends is the current list of backends; a reload swaps it, so callers
// keep the snapshot they got (an in-flight call finishes on its backend).
func (s *Shim) backends() []*Backend {
	s.backendsMu.RLock()
	defer s.backendsMu.RUnlock()
	return s.Backends
}

func (s *Shim) backend(name string) *Backend {
	for _, b := range s.backends() {
		if b.Name == name {
			return b
		}
	}
	return nil
}

// start boots the default backend in the background; handle waits on it.
func (s *Shim) start(ctx context.Context) {
	s.http = &http.Client{} // tool calls (e.g. analysis) can be slow; rely on ctx
	s.booted = make(chan struct{})
	s.remotesSig = s.remotesStamp()
	go func() {
		err := s.local().boot(ctx, s.Project)
		s.bootErr = err
		close(s.booted)
		s.afterBoot(err)
	}()
}

// Run serves MCP on in/out until in closes.
func (s *Shim) Run(ctx context.Context, in io.Reader, out io.Writer) error {
	s.out = out
	s.start(ctx)

	r := bufio.NewReaderSize(in, 1<<20)
	var wg sync.WaitGroup
	for {
		line, err := r.ReadBytes('\n')
		if len(bytes.TrimSpace(line)) > 0 {
			var msg message
			if jerr := json.Unmarshal(line, &msg); jerr != nil {
				s.send(message{JSONRPC: "2.0", ID: json.RawMessage("null"), Error: &rpcError{-32700, "parse error: " + jerr.Error()}})
			} else if msg.Method != "" { // responses from the client: stateless server never asks
				wg.Add(1)
				go func() { defer wg.Done(); s.handle(ctx, msg, s.send) }()
			}
		}
		if err != nil {
			wg.Wait()
			if errors.Is(err, io.EOF) {
				return nil
			}
			return err
		}
	}
}

func (s *Shim) handle(ctx context.Context, msg message, out func(message)) {
	s.touch()
	s.reloadRemotes()
	switch msg.Method {
	case "initialize", "tools/list":
		wait := cacheWait
		if s.Stateless {
			wait = statelessWait
		}
		booted := s.waitBooted(ctx, wait) == nil
		if !booted || s.bootErr != nil { // bootErr is only read once booted is closed
			if cached := s.cached(msg.Method); cached != nil {
				s.reply(out, msg, cached)
				return
			}
			// Nothing cached and SonarQube is still starting or can't start
			// (e.g. Docker down): come up anyway with the sonarless_* tools so
			// the agent isn't stuck; tools/list_changed follows once it's up.
			reason := "SonarQube is starting (the first start can take a minute); its tools appear when it is up."
			if booted {
				reason = "SonarQube is not available right now: " + s.bootErr.Error()
			}
			if s.Stateless {
				reason += " If they don't appear by themselves, reconnect this MCP server (e.g. /mcp in Claude Code) once it is up."
			}
			s.degradedSent.Store(true)
			s.reply(out, msg, s.degraded(msg, reason))
			return
		}
	}
	if msg.Method == "tools/call" && msg.isRequest() {
		var p struct {
			Name string `json:"name"`
		}
		_ = json.Unmarshal(msg.Params, &p)
		if t := s.localTool(p.Name); t != nil {
			s.runLocal(ctx, out, msg, t)
			return
		}
	}
	if !msg.isRequest() {
		if s.waitBooted(ctx, 0) == nil && s.bootErr == nil {
			_, _ = s.forward(ctx, s.local(), msg) // notifications: best effort
		}
		return
	}
	if err := s.waitBooted(ctx, -1); err != nil {
		return // ctx cancelled: client went away
	}
	target := s.local()
	var notes []string
	if msg.Method == "tools/call" {
		var err error
		if target, msg.Params, notes, err = s.route(ctx, msg.Params); err != nil {
			var te toolError
			if errors.As(err, &te) {
				s.toolFailure(out, msg, te.Error())
			} else {
				out(message{JSONRPC: "2.0", ID: msg.ID, Error: &rpcError{-32602, "sonarless-mcp: " + err.Error()}})
			}
			return
		}
	}
	var scanNote string
	if msg.Method == "tools/call" && target == s.local() {
		scanNote = s.waitForScan(ctx, msg.Params)
	}
	var replies []message
	var err error
	if msg.Method == "tools/call" {
		replies, err = s.callTool(ctx, target, msg)
		if err == nil && target.Remote {
			s.remoteNotes(ctx, target, msg, replies)
		}
	} else {
		replies, err = s.forward(ctx, target, msg)
	}
	if err != nil {
		if msg.Method == "tools/call" {
			s.toolFailure(out, msg, err.Error())
		} else {
			out(message{JSONRPC: "2.0", ID: msg.ID, Error: &rpcError{-32603, "sonarless-mcp: " + err.Error()}})
		}
		return
	}
	answered := false
	for _, r := range replies {
		if string(r.ID) == string(msg.ID) {
			answered = true
		}
		if r.Error == nil && string(r.ID) == string(msg.ID) {
			switch msg.Method {
			case "initialize":
				s.store("initialize", r.Result)
				r.Result = s.annotateInitialize(r.Result)
			case "tools/list":
				s.store("tools/list", r.Result)
				r.Result = s.annotateTools(r.Result)
			case "tools/call":
				if scanNote != "" {
					r.Result = appendResultText(r.Result, scanNote)
				}
				r.Result = withNotes(r.Result, notes)
			}
		}
		out(r)
	}
	if !answered { // empty/garbled body or a 202 to a request: never leave the client waiting
		const why = "the SonarQube MCP server returned no answer for this request"
		if msg.Method == "tools/call" {
			s.toolFailure(out, msg, why)
		} else {
			out(message{JSONRPC: "2.0", ID: msg.ID, Error: &rpcError{-32603, "sonarless-mcp: " + why}})
		}
	}
}

// notConnected reports whether err happened before the request reached the
// server (refused/unreachable), so resending it can't duplicate an effect.
func notConnected(err error) bool {
	var op *net.OpError
	if errors.As(err, &op) && op.Op == "dial" {
		return true
	}
	return errors.Is(err, syscall.ECONNREFUSED)
}

// dropped reports whether the connection failed after the request was sent:
// the bridge reset or closed it (crashed, restarted, killed) before answering.
func dropped(err error) bool {
	if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) ||
		errors.Is(err, syscall.ECONNRESET) || errors.Is(err, syscall.ECONNABORTED) || errors.Is(err, syscall.EPIPE) {
		return true
	}
	// Windows reports WSAECONNRESET and friends, which are not the errnos above.
	msg := strings.ToLower(err.Error())
	for _, s := range []string{"connection reset", "broken pipe", "forcibly closed", "connection was aborted"} {
		if strings.Contains(msg, s) {
			return true
		}
	}
	return false
}

// resendable reports whether sending msg twice has the same effect as once:
// any request but tools/call (initialize, tools/list, ping), and calls of
// tools the server marks read-only. A tool without the hint is assumed to
// change data.
func (s *Shim) resendable(msg message) bool {
	if msg.Method != "tools/call" {
		return true
	}
	var p struct {
		Name string `json:"name"`
	}
	_ = json.Unmarshal(msg.Params, &p)
	return readOnlyTool(p.Name, s.cached("tools/list"))
}

// readOnlyTool reads a tool's readOnlyHint annotation from a tools/list.
func readOnlyTool(tool string, list json.RawMessage) bool {
	var r struct {
		Tools []struct {
			Name        string `json:"name"`
			Annotations struct {
				ReadOnlyHint bool `json:"readOnlyHint"`
			} `json:"annotations"`
		} `json:"tools"`
	}
	if json.Unmarshal(list, &r) != nil {
		return false
	}
	for _, t := range r.Tools {
		if t.Name == tool {
			return t.Annotations.ReadOnlyHint
		}
	}
	return false
}

// droppedError explains a connection the backend's MCP bridge dropped: what
// happened to the call, and how the agent (or user) checks the bridge.
func (s *Shim) droppedError(b *Backend, msg message, err, bootErr error, resent bool) error {
	check := "Check: `sonarless-mcp status` (or the sonarless_status tool) shows whether its container runs"
	if b.Remote {
		check += ", `sonarless-mcp remote list` whether the remote answers; meanwhile server \"local\" still works"
	}
	check += "."
	switch {
	case !s.resendable(msg):
		return fmt.Errorf("the %s MCP bridge dropped the connection during the call (%v); it was not sent again because "+
			"the tool can change data, so it may or may not have been applied: check before calling again. %s",
			b.Name, err, check)
	case bootErr != nil:
		return fmt.Errorf("the %s MCP bridge dropped the connection (%v) and could not be restarted: %v. %s",
			b.Name, err, bootErr, check)
	case resent:
		return fmt.Errorf("the %s MCP bridge dropped the connection again after a restart (%v); the call was tried twice. %s",
			b.Name, err, check)
	}
	return fmt.Errorf("the %s MCP bridge dropped the connection (%v). %s", b.Name, err, check)
}

// route picks the backend for a tools/call (its `server` argument, default
// local), boots it if needed, and fills in that backend's defaults.
func (s *Shim) route(ctx context.Context, params json.RawMessage) (*Backend, json.RawMessage, []string, error) {
	var p struct {
		Arguments map[string]any `json:"arguments"`
	}
	_ = json.Unmarshal(params, &p)
	name, _ := p.Arguments["server"].(string)
	b := s.local()
	if name != "" && name != b.Name {
		if b = s.backend(name); b == nil {
			return nil, nil, nil, fmt.Errorf("unknown server %q (known: %s)", name, strings.Join(s.names(), ", "))
		}
	}
	if b.Remote {
		if err := b.reachable(ctx); err != nil {
			b.ready.Store(false) // re-boot (container, project check) once it is back
			return nil, nil, nil, toolError{err}
		}
	}
	if !b.ready.Load() {
		err := b.boot(ctx, s.Project)
		s.afterBoot(err)
		if err != nil {
			return nil, nil, nil, toolError{err}
		}
	}
	b.checkProject(ctx, s.Project, false)
	var call struct {
		Name string `json:"name"`
	}
	_ = json.Unmarshal(params, &call)
	s.ensureSchemas(ctx, b, call.Name)
	out, notes, err := s.fillDefaults(b, params)
	if err != nil {
		return nil, nil, nil, toolError{err}
	}
	return b, out, notes, nil
}

// schemaWait bounds the tools/list a call fetches when its schema is unknown.
var schemaWait = 10 * time.Second

// ensureSchemas makes sure the cached tools/list has the tool's schema,
// which fillDefaults reads to know where the project goes. A call sent
// right after initialize (before the client's tools/list was answered, or
// with no tools/list at all) would otherwise go out without the project
// default. A tool still unknown after a fresh list is not fetched again
// for a minute.
func (s *Shim) ensureSchemas(ctx context.Context, b *Backend, tool string) {
	if tool == "" || toolSchema(tool, s.cached("tools/list")) != nil {
		return
	}
	s.schemasMu.Lock()
	defer s.schemasMu.Unlock()
	list := s.cached("tools/list")
	if toolSchema(tool, list) != nil || (list != nil && time.Since(s.schemasAt) < time.Minute) {
		return // listed meanwhile, or listed lately without this tool
	}
	lctx, cancel := context.WithTimeout(ctx, schemaWait)
	defer cancel()
	id := json.RawMessage(`"sonarless-schemas"`)
	replies, err := s.forward(lctx, b, message{JSONRPC: "2.0", ID: id, Method: "tools/list"})
	if err != nil {
		return
	}
	for _, r := range replies {
		if string(r.ID) == string(id) && r.Error == nil && len(r.Result) > 0 {
			s.store("tools/list", r.Result)
			s.schemasAt = time.Now()
		}
	}
}

// toolError is a failure the agent should see as a failed tool call (it can
// recover, e.g. by using the local server) rather than a protocol error.
type toolError struct{ error }

// toolFailure answers a tools/call with an MCP tool error result.
func (s *Shim) toolFailure(out func(message), req message, text string) {
	res, _ := json.Marshal(map[string]any{
		"isError": true,
		"content": []map[string]string{{"type": "text", "text": "sonarless-mcp: " + text}},
	})
	out(message{JSONRPC: "2.0", ID: req.ID, Result: res})
}

func (s *Shim) names() []string {
	var out []string
	for _, b := range s.backends() {
		out = append(out, b.Name)
	}
	return out
}

// waitBooted waits for the first boot attempt: max<0 forever, 0 non-blocking.
func (s *Shim) waitBooted(ctx context.Context, max time.Duration) error {
	if max == 0 {
		select {
		case <-s.booted:
			return nil
		default:
			return errors.New("booting")
		}
	}
	var timeout <-chan time.Time
	if max > 0 {
		timeout = time.After(max)
	}
	select {
	case <-s.booted:
		return nil
	case <-timeout:
		return errors.New("still booting")
	case <-ctx.Done():
		return ctx.Err()
	}
}

// forward POSTs one message to a backend and returns the JSON-RPC replies.
// It recovers once from a rejected token, and once from a connection that
// failed: containers stopped (e.g. after the idle watcher ran), or a bridge
// that dropped the connection mid-request (crashed or restarting).
func (s *Shim) forward(ctx context.Context, b *Backend, msg message) ([]message, error) {
	body, _ := json.Marshal(msg)
	rebooted := false
	for attempt := 0; ; attempt++ {
		replies, status, err := s.post(ctx, b, body)
		switch {
		case err == nil && status == http.StatusUnauthorized && attempt == 0:
			if rerr := b.refresh(ctx, true); rerr != nil {
				return nil, rerr
			}
			continue
		case err != nil && !rebooted && ctx.Err() == nil && (notConnected(err) || dropped(err) && s.resendable(msg)):
			// Nothing was sent (containers stopped or restarting), or the
			// request reached a bridge that dropped it and sending it twice
			// changes nothing (a read-only tool): boot and send again, once.
			// Other calls are not resent: one that changes an issue may have
			// happened.
			rebooted = true
			b.ready.Store(false)
			berr := b.boot(ctx, s.Project)
			s.afterBoot(berr)
			if berr != nil {
				if dropped(err) {
					return nil, s.droppedError(b, msg, err, berr, false)
				}
				return nil, berr
			}
			continue
		case err != nil && ctx.Err() == nil && dropped(err):
			b.ready.Store(false) // the next call checks the bridge (and restarts it) first
			return nil, s.droppedError(b, msg, err, nil, rebooted)
		case err != nil:
			return nil, err
		case status == http.StatusUnauthorized:
			return nil, fmt.Errorf("%s SonarQube rejected the token", b.Name)
		case status/100 != 2:
			if len(replies) > 0 {
				return replies, nil // JSON-RPC error body
			}
			return nil, fmt.Errorf("%s MCP server returned HTTP %d", b.Name, status)
		}
		return replies, nil
	}
}

func (s *Shim) post(ctx context.Context, b *Backend, body []byte) ([]message, int, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, b.MCPURL, bytes.NewReader(body))
	if err != nil {
		return nil, 0, err
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Accept", "application/json, text/event-stream")
	req.Header.Set("Authorization", "Bearer "+b.currentToken())
	if b.Engine != nil {
		rec := &recorder{header: http.Header{}, status: http.StatusOK}
		b.Engine.ServeHTTP(rec, req)
		if rec.status == http.StatusAccepted {
			return nil, rec.status, nil
		}
		return decodeMessages(rec.body.Bytes()), rec.status, nil
	}
	resp, err := s.http.Do(req)
	if err != nil {
		return nil, 0, err
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusAccepted {
		return nil, resp.StatusCode, nil
	}
	if strings.HasPrefix(resp.Header.Get("Content-Type"), "text/event-stream") {
		msgs, err := readSSE(resp.Body)
		return msgs, resp.StatusCode, err
	}
	b2, err := io.ReadAll(resp.Body)
	if err != nil {
		return nil, resp.StatusCode, err
	}
	return decodeMessages(b2), resp.StatusCode, nil
}

// recorder collects an in-process engine's answer.
type recorder struct {
	header http.Header
	status int
	body   bytes.Buffer
}

func (r *recorder) Header() http.Header         { return r.header }
func (r *recorder) Write(b []byte) (int, error) { return r.body.Write(b) }
func (r *recorder) WriteHeader(status int)      { r.status = status }

// decodeMessages parses a JSON-RPC message or batch; garbage yields nothing.
func decodeMessages(b []byte) []message {
	b = bytes.TrimSpace(b)
	if len(b) == 0 {
		return nil
	}
	if b[0] == '[' {
		var batch []message
		_ = json.Unmarshal(b, &batch)
		return batch
	}
	var m message
	if json.Unmarshal(b, &m) != nil {
		return nil
	}
	return []message{m}
}

// readSSE collects the JSON-RPC messages from a text/event-stream body.
func readSSE(r io.Reader) ([]message, error) {
	var out []message
	var data strings.Builder
	sc := bufio.NewScanner(r)
	sc.Buffer(make([]byte, 64<<10), 16<<20)
	flush := func() {
		if data.Len() > 0 {
			out = append(out, decodeMessages([]byte(data.String()))...)
			data.Reset()
		}
	}
	for sc.Scan() {
		line := sc.Text()
		switch {
		case line == "":
			flush()
		case strings.HasPrefix(line, "data:"):
			if data.Len() > 0 {
				data.WriteByte('\n')
			}
			data.WriteString(strings.TrimPrefix(strings.TrimPrefix(line, "data:"), " "))
		}
	}
	flush()
	return out, sc.Err()
}

// afterBoot runs after a boot attempt of the local server: keep the idle
// watcher alive (it exits after stopping the containers) and, if clients were
// answered without SonarQube's tools, tell them the list changed.
func (s *Shim) afterBoot(err error) {
	if err != nil {
		return
	}
	if werr := idle.EnsureWatcher(s.Cfg); werr != nil && s.Log != nil {
		fmt.Fprintf(s.Log, "sonarless-mcp: idle watcher not started: %v\n", werr)
	}
	if s.degradedSent.Swap(false) {
		s.send(message{JSONRPC: "2.0", Method: "notifications/tools/list_changed"})
	}
}

// degraded answers initialize/tools/list without a SonarQube MCP server.
func (s *Shim) degraded(req message, reason string) json.RawMessage {
	if req.Method == "tools/list" {
		return json.RawMessage(`{"tools":[]}`)
	}
	var p struct {
		ProtocolVersion string `json:"protocolVersion"`
	}
	_ = json.Unmarshal(req.Params, &p)
	if p.ProtocolVersion == "" {
		p.ProtocolVersion = "2025-06-18"
	}
	b, _ := json.Marshal(map[string]any{
		"protocolVersion": p.ProtocolVersion,
		"capabilities":    map[string]any{"tools": map[string]any{"listChanged": true}},
		"serverInfo":      map[string]any{"name": "sonarless-mcp"},
		"instructions":    reason,
	})
	return b
}

func (s *Shim) reply(out func(message), req message, result json.RawMessage) {
	switch req.Method {
	case "initialize":
		result = s.annotateInitialize(result)
	case "tools/list":
		result = s.annotateTools(result)
	}
	out(message{JSONRPC: "2.0", ID: req.ID, Result: result})
}

func (s *Shim) send(m message) {
	m.JSONRPC = "2.0"
	if s.out == nil { // HTTP (gateway): push on its event streams, if any
		if s.notify != nil {
			s.notify(m)
		}
		return
	}
	b, err := json.Marshal(m)
	if err != nil {
		return
	}
	s.outMu.Lock()
	defer s.outMu.Unlock()
	_, _ = s.out.Write(append(b, '\n'))
}

// remotesStamp identifies the current version of remotes.json and of the
// remotes' token files (remotes/<name>.token), so a token written on its own
// reloads too. A few stats per request are cheap next to the HTTP call.
func (s *Shim) remotesStamp() string {
	if s.Cfg == nil {
		return ""
	}
	files, _ := filepath.Glob(filepath.Join(s.Cfg.ConfigDir, "remotes", "*.token"))
	files = append(files, filepath.Join(s.Cfg.ConfigDir, "remotes.json"))
	var b strings.Builder
	for _, f := range files {
		if fi, err := os.Stat(f); err == nil {
			fmt.Fprintf(&b, "%s:%d/%d;", filepath.Base(f), fi.Size(), fi.ModTime().UnixNano())
		}
	}
	return b.String()
}

// reloadRetryAfter is how long a failed reload waits before the unchanged
// files are tried again.
var reloadRetryAfter = 10 * time.Second

// reloadRemotes picks up remotes.json and token changes (remote add,
// update, remove) without a client restart: the remote backends are rebuilt,
// the booted local one is kept, and clients are told the tool list (its
// `server` choices) changed. Requests already routed finish on the old backends.
func (s *Shim) reloadRemotes() {
	if s.Reload == nil {
		return
	}
	stamp := s.remotesStamp()
	s.remotesMu.Lock()
	defer s.remotesMu.Unlock()
	if stamp == s.remotesSig && (s.remotesRetry.IsZero() || time.Now().Before(s.remotesRetry)) {
		return
	}
	s.remotesSig = stamp
	fresh, err := s.Reload()
	if err != nil || len(fresh) == 0 {
		// Try the same files again after a pause rather than on every request.
		s.remotesRetry = time.Now().Add(reloadRetryAfter)
		if s.Log != nil {
			fmt.Fprintf(s.Log, "sonarless-mcp: remotes changed but could not be reloaded (retrying in %s): %v\n", reloadRetryAfter, err)
		}
		return
	}
	s.remotesRetry = time.Time{}
	next := append([]*Backend{s.local()}, fresh[1:]...)
	s.backendsMu.Lock()
	s.Backends = next
	s.backendsMu.Unlock()
	s.send(message{JSONRPC: "2.0", Method: "notifications/tools/list_changed"})
}

// touch records activity for the idle watcher, at most every 30s.
func (s *Shim) touch() {
	s.touchMu.Lock()
	defer s.touchMu.Unlock()
	if time.Since(s.lastTouch) > 30*time.Second {
		idle.Touch(s.Cfg)
		s.lastTouch = time.Now()
	}
}

// --- response cache (answers initialize/tools/list during a cold start) ---

func (s *Shim) cacheFile() string { return filepath.Join(s.Cfg.CacheDir, "mcp-cache.json") }

// cacheMu guards cacheMem and serializes this process's cache writes: a
// gateway runs many shims, and all of them share the one cache file.
var cacheMu sync.Mutex

// cacheMem holds, per cache file, the results this process has stored or read.
// In-process readers answer from it, so a call never loses its tool schemas
// because the file was being replaced (on Windows a reader and a rename lock
// each other out; macOS readers can fail transiently too). The file is only
// how the next process starts warm.
var cacheMem = map[string]map[string]json.RawMessage{}

// cacheTries and cacheRetryWait bound the retries of a cache read or replace
// that failed because another reader or writer had the file at that moment.
const (
	cacheTries     = 5
	cacheRetryWait = 10 * time.Millisecond
)

func (s *Shim) cached(method string) json.RawMessage {
	path := s.cacheFile()
	cacheMu.Lock()
	r, ok := cacheMem[path][method]
	cacheMu.Unlock()
	if ok {
		return r
	}
	c, err := readCache(path)
	if err != nil {
		return nil // unknown for now; the next call reads the file again
	}
	r, ok = c[method]
	if !ok {
		return nil
	}
	cacheMu.Lock()
	if _, seen := cacheMem[path][method]; !seen { // a store meanwhile wins
		remember(path, method, r)
	}
	r = cacheMem[path][method]
	cacheMu.Unlock()
	return r
}

// remember records a result in cacheMem; the caller holds cacheMu.
func remember(path, method string, result json.RawMessage) {
	if cacheMem[path] == nil {
		cacheMem[path] = map[string]json.RawMessage{}
	}
	cacheMem[path][method] = result
}

// readCache reads the cache file, retrying briefly when the read fails or
// finds partial JSON. A missing file is an empty cache; any other failure is
// returned, so callers treat the cache as unknown rather than empty.
func readCache(path string) (map[string]json.RawMessage, error) {
	var err error
	for try := 0; try < cacheTries; try++ {
		if try > 0 {
			time.Sleep(cacheRetryWait)
		}
		var b []byte
		if b, err = os.ReadFile(path); errors.Is(err, os.ErrNotExist) {
			return map[string]json.RawMessage{}, nil
		} else if err != nil {
			continue
		}
		c := map[string]json.RawMessage{}
		if err = json.Unmarshal(b, &c); err == nil {
			return c, nil
		}
	}
	return nil, err
}

// store records a result in memory and in the cache file. Each write goes to
// its own temp file, renamed over the cache once complete: writers sharing one
// temp name truncated the file another had just renamed into place, so a
// concurrent reader saw an empty cache. The read-modify-write runs under a lock
// (in-process and across processes) so concurrent stores of different methods
// don't drop each other; if the file can't be read, the entries this process
// knows are written rather than an otherwise empty cache.
func (s *Shim) store(method string, result json.RawMessage) {
	path := s.cacheFile()
	cacheMu.Lock()
	defer cacheMu.Unlock()
	remember(path, method, result)
	if unlock, err := sonar.LockFile(s.Cfg.CacheDir, "mcp-cache.lock"); err == nil {
		defer unlock()
	}
	c := map[string]json.RawMessage{}
	for m, r := range cacheMem[path] {
		c[m] = r
	}
	if disk, err := readCache(path); err == nil {
		for m, r := range disk {
			c[m] = r
		}
	}
	c[method] = result
	b, _ := json.Marshal(c)
	_ = os.MkdirAll(s.Cfg.CacheDir, 0o755)
	f, err := os.CreateTemp(s.Cfg.CacheDir, "mcp-cache-*.tmp")
	if err != nil {
		return
	}
	_, werr := f.Write(b)
	if cerr := f.Close(); werr == nil {
		werr = cerr
	}
	if werr != nil || replaceFile(f.Name(), path) != nil {
		_ = os.Remove(f.Name())
	}
}

// replaceFile renames src over dst, retrying briefly: on Windows the rename
// fails while another process reads dst (Go opens files without
// FILE_SHARE_DELETE), and the reader is done within moments.
func replaceFile(src, dst string) error {
	var err error
	for try := 0; try < cacheTries; try++ {
		if try > 0 {
			time.Sleep(cacheRetryWait)
		}
		if err = os.Rename(src, dst); err == nil {
			return nil
		}
	}
	return err
}
