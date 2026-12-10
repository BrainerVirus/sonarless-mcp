package mcp

import (
	"encoding/json"
	"strings"
)

// WorkspaceArg is the tool argument a client without a workspace header
// names its project directory with. MCP deprecates roots (2026-07-28) in
// favour of passing directories as tool parameters, and VS Code's Copilot
// harness and Grok Build's terminal UI cannot put the workspace in a header.
const WorkspaceArg = "workspace"

const workspaceArgHelp = "Absolute path of the project directory you are working in. sonarless-mcp uses its " +
	"SonarQube project (projectKey defaults to it) and scans it. Pass it on every call."

// workspaceNote tells such a client to pass the argument.
const workspaceNote = "\n\nThis connection did not say which project it is working in: pass `" + WorkspaceArg +
	"` (the absolute path of the project directory) on every tool call, and the tools default projectKey to " +
	"that project's SonarQube key."

// takeWorkspaceArg reports the workspace a tools/call names in its
// arguments, and the message with that argument removed (servers reject
// arguments they don't know).
func takeWorkspaceArg(m message) (ws string, rest message, ok bool) {
	if m.Method != "tools/call" || len(m.Params) == 0 {
		return "", m, false
	}
	var raw map[string]json.RawMessage
	if json.Unmarshal(m.Params, &raw) != nil {
		return "", m, false
	}
	var args map[string]json.RawMessage
	if json.Unmarshal(raw["arguments"], &args) != nil {
		return "", m, false
	}
	v, found := args[WorkspaceArg]
	if !found {
		return "", m, false
	}
	_ = json.Unmarshal(v, &ws)
	delete(args, WorkspaceArg)
	b, err := json.Marshal(args)
	if err != nil {
		return "", m, false
	}
	raw["arguments"] = b
	params, err := json.Marshal(raw)
	if err != nil {
		return "", m, false
	}
	m.Params = params
	return strings.TrimSpace(ws), m, true
}

// toolErrorResult is the result of a tools/call that failed in a way the
// agent can fix.
func toolErrorResult(text string) json.RawMessage {
	b, _ := json.Marshal(map[string]any{
		"isError": true,
		"content": []map[string]string{{"type": "text", "text": "sonarless-mcp: " + text}},
	})
	return b
}

// annotateWorkspaceArg adds the workspace argument to every tool of a
// tools/list result, for a session without a workspace.
func annotateWorkspaceArg(result json.RawMessage) json.RawMessage {
	var r map[string]any
	if json.Unmarshal(result, &r) != nil {
		return result
	}
	tools, _ := r["tools"].([]any)
	for _, x := range tools {
		t, _ := x.(map[string]any)
		if t == nil {
			continue
		}
		schema, _ := t["inputSchema"].(map[string]any)
		if schema == nil {
			schema = map[string]any{"type": "object"}
			t["inputSchema"] = schema
		}
		props, _ := schema["properties"].(map[string]any)
		if props == nil {
			props = map[string]any{}
			schema["properties"] = props
		}
		props[WorkspaceArg] = map[string]any{"type": "string", "description": workspaceArgHelp}
	}
	b, err := json.Marshal(r)
	if err != nil {
		return result
	}
	return b
}
