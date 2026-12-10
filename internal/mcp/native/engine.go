// Package native answers the SonarQube MCP server's default tools inside
// sonarless-mcp, from the SonarQube Web API, so no sonarqube-mcp container
// (and no JVM) is needed. It serves the upstream tools/list verbatim
// (tools.json, captured from sonarqube-mcp) and mirrors each tool's output.
//
// The Engine is an http.Handler speaking the same JSON-RPC over HTTP POST the
// shim sends to the container: one message per request, the SonarQube token
// as its bearer token.
package native

import (
	_ "embed"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"
	"sync"
)

//go:embed tools.json
var toolsJSON []byte

// toolsets maps each tool to its upstream toolset (ToolCategory).
var toolsets = map[string]string{
	"search_my_sonarqube_projects":    "projects",
	"list_branches":                   "projects",
	"list_pull_requests":              "projects",
	"search_sonar_issues_in_projects": "issues",
	"change_sonar_issue_status":       "issues",
	"get_project_quality_gate_status": "quality-gates",
	"list_quality_gates":              "quality-gates",
	"get_component_measures":          "measures",
	"search_metrics":                  "measures",
	"show_rule":                       "rules",
	"search_security_hotspots":        "security-hotspots",
	"show_security_hotspot":           "security-hotspots",
	"change_security_hotspot_status":  "security-hotspots",
	"get_duplications":                "duplications",
	"search_duplicated_files":         "duplications",
	"get_file_coverage_details":       "coverage",
	"search_files_by_coverage":        "coverage",
}

// UpstreamVersion is the sonarqube-mcp release tools.json and the tool
// outputs mirror.
const UpstreamVersion = "1.34.0.5518"

// ServerName is the serverInfo name upstream reports; agents and clients
// see the same server whichever engine answers.
const ServerName = "sonarqube-mcp-server"

// Engine answers MCP requests for one SonarQube server.
type Engine struct {
	// BaseURL is the SonarQube server's URL as seen from this process.
	BaseURL string
	// Toolsets is SONARLESS_MCP_TOOLSETS: comma-separated toolset names, or
	// "" / "default" for every tool. projects is always on, like upstream.
	Toolsets string
	// ReadOnly drops the tools that change SonarQube (SONARLESS_MCP_READ_ONLY).
	ReadOnly bool
	// Version is sonarless-mcp's own; serverInfo reports
	// UpstreamVersion+sonarless.<Version>.
	Version string
	// HTTP calls SonarQube; nil uses http.DefaultClient.
	HTTP *http.Client

	once    sync.Once
	tools   []json.RawMessage
	schemas map[string]*schema // by tool name: the tools this engine serves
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

// Tools is the upstream tool list, unfiltered, as embedded.
func Tools() []json.RawMessage {
	var all []json.RawMessage
	_ = json.Unmarshal(toolsJSON, &all)
	return all
}

func (e *Engine) load() {
	e.once.Do(func() {
		enabled := map[string]bool{"projects": true}
		all := strings.TrimSpace(e.Toolsets) == "" || strings.EqualFold(strings.TrimSpace(e.Toolsets), "default")
		for _, t := range strings.Split(e.Toolsets, ",") {
			enabled[strings.TrimSpace(t)] = true
		}
		e.schemas = map[string]*schema{}
		for _, raw := range Tools() {
			var t struct {
				Name        string  `json:"name"`
				InputSchema *schema `json:"inputSchema"`
				Annotations struct {
					ReadOnlyHint bool `json:"readOnlyHint"`
				} `json:"annotations"`
			}
			if json.Unmarshal(raw, &t) != nil {
				continue
			}
			if !all && !enabled[toolsets[t.Name]] {
				continue
			}
			if e.ReadOnly && !t.Annotations.ReadOnlyHint {
				continue
			}
			e.tools = append(e.tools, raw)
			if t.InputSchema == nil {
				t.InputSchema = &schema{}
			}
			e.schemas[t.Name] = t.InputSchema
		}
	})
}

// Unsupported lists the toolsets in spec the native engine has no tools for
// (they need the Java engine), for a warning.
func Unsupported(spec string) []string {
	have := map[string]bool{}
	for _, ts := range toolsets {
		have[ts] = true
	}
	var out []string
	if strings.TrimSpace(spec) == "" || strings.EqualFold(strings.TrimSpace(spec), "default") {
		return nil
	}
	for _, t := range strings.Split(spec, ",") {
		if t = strings.TrimSpace(t); t != "" && !have[t] {
			out = append(out, t)
		}
	}
	return out
}

// protocolVersions are the MCP revisions the engine accepts as asked.
var protocolVersions = []string{"2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"}

// instructions is what upstream (1.34, SonarQube Server, HTTP) sends at
// initialize, verbatim.
const instructions = "Transform your code quality workflow with SonarQube integration. Monitor project health, investigate issues, and understand quality gates.\n## Branch vs Pull Request Context\nSonarQube Server has two analysis contexts: branches and pull requests.\n- Branch analysis: use `branch`. Discover names with `list_branches`, or pass the current git branch name directly.\n- Pull request analysis: use `pullRequest`. Discover keys with `list_pull_requests`.\n- If the user is working on a pull request, prefer `pullRequest`. Otherwise use `branch`.\n- Never pass a git branch name to a pullRequest parameter — it expects the SonarQube PR key.\n- Never provide both branch and pullRequest on the same call.\n- Omit both to query the default (main) branch analysis.\n\n## Project Key Resolution\nAlways resolve the project key using the following lookup order:\n1. Check for a `.sonarlint/connectedMode.json` file in the workspace root or any parent directory - use the `projectKey` field.\n2. Search for `sonar.projectKey` in project config files at the root folder: `sonar-project.properties`, `pom.xml`, `build.gradle`, `build.gradle.kts`, `package.json`.\n3. Search for `sonar.projectKey` in CI/CD pipeline files: `.github/workflows/*.yml`, `Jenkinsfile`, `.gitlab-ci.yml`, `azure-pipelines.yml`, `.circleci/config.yml`.\n4. When a user mentions a project by name, use `search_my_sonarqube_projects` to find the exact key.\n5. If no key is found, use `search_my_sonarqube_projects` to list projects.\nAn incorrect project key will silently return results from the wrong project.\n"

func (e *Engine) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		w.WriteHeader(http.StatusMethodNotAllowed)
		return
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, 16<<20))
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	var msg message
	if err := json.Unmarshal(body, &msg); err != nil {
		writeJSON(w, message{JSONRPC: "2.0", ID: json.RawMessage("null"), Error: &rpcError{-32700, "Parse error: " + err.Error()}})
		return
	}
	if len(msg.ID) == 0 || string(msg.ID) == "null" { // notification
		w.WriteHeader(http.StatusAccepted)
		return
	}
	token := strings.TrimSpace(strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer"))
	reply := message{JSONRPC: "2.0", ID: msg.ID}
	switch msg.Method {
	case "initialize":
		reply.Result = e.initialize(msg.Params)
	case "ping":
		reply.Result = json.RawMessage(`{}`)
	case "tools/list":
		e.load()
		b, _ := json.Marshal(map[string]any{"tools": e.tools})
		reply.Result = b
	case "tools/call":
		res, rerr, err := e.call(r, token, msg.Params)
		if errors.Is(err, errUnauthorized) {
			w.WriteHeader(http.StatusUnauthorized) // the shim refreshes the token and resends
			return
		}
		reply.Result, reply.Error = res, rerr
	default:
		reply.Error = &rpcError{-32601, "Method not found: " + msg.Method}
	}
	writeJSON(w, reply)
}

func writeJSON(w http.ResponseWriter, m message) {
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(m)
}

func (e *Engine) initialize(params json.RawMessage) json.RawMessage {
	var p struct {
		ProtocolVersion string `json:"protocolVersion"`
	}
	_ = json.Unmarshal(params, &p)
	version := protocolVersions[len(protocolVersions)-2]
	for _, v := range protocolVersions {
		if v == p.ProtocolVersion {
			version = v
		}
	}
	b, _ := json.Marshal(map[string]any{
		"protocolVersion": version,
		"capabilities":    map[string]any{"tools": map[string]any{"listChanged": true}},
		"serverInfo":      map[string]any{"name": ServerName, "version": UpstreamVersion + "+sonarless." + e.Version},
		"instructions":    instructions,
	})
	return b
}

// call runs one tools/call. A protocol problem (unknown tool) is a JSON-RPC
// error; everything else is a tool result, isError set on failure. Only
// errUnauthorized comes back as an error.
func (e *Engine) call(r *http.Request, token string, params json.RawMessage) (json.RawMessage, *rpcError, error) {
	e.load()
	var p struct {
		Name      string          `json:"name"`
		Arguments json.RawMessage `json:"arguments"`
	}
	if err := json.Unmarshal(params, &p); err != nil {
		return nil, &rpcError{-32602, "Invalid params: " + err.Error()}, nil
	}
	run, ok := handlers[p.Name]
	sch := e.schemas[p.Name]
	if !ok || sch == nil {
		return nil, &rpcError{-32601, "Tool not found: " + p.Name}, nil
	}
	if errs := sch.validate(p.Arguments); len(errs) > 0 {
		return toolResult(validationError(p.Name, errs), true), nil, nil
	}
	hc := e.HTTP
	if hc == nil {
		hc = http.DefaultClient
	}
	c := &client{ctx: r.Context(), http: hc, base: e.BaseURL, token: token}
	a, err := parseArgs(p.Arguments)
	var out any
	if err == nil {
		out, err = run(c, a)
	}
	if errors.Is(err, errUnauthorized) {
		return nil, nil, err
	}
	if err != nil {
		var f failure
		text := "An error occurred during the tool execution: " + formatError(err)
		if errors.As(err, &f) {
			text = string(f)
		}
		return toolResult(text, true), nil, nil
	}
	// Jackson leaves <, > and & as they are (rule descriptions are HTML).
	var b strings.Builder
	enc := json.NewEncoder(&b)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(out); err != nil {
		return toolResult("An error occurred during the tool execution: "+err.Error(), true), nil, nil
	}
	return toolResult(strings.TrimSuffix(b.String(), "\n"), false), nil, nil
}

func toolResult(text string, isError bool) json.RawMessage {
	b, _ := json.Marshal(struct {
		Content []map[string]string `json:"content"`
		IsError bool                `json:"isError"`
	}{[]map[string]string{{"type": "text", "text": text}}, isError})
	return b
}
