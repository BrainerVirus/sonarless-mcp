package mcp

import (
	"encoding/json"
	"fmt"
	"strings"
)

// RemotesNote follows the `server` choices in the instructions of a workspace
// with remotes. The skill bench's fake server sends the same text.
const RemotesNote = " Use the local server by default (the current working copy); query a remote one only when the user asks" +
	" about CI or remote results. Remotes can be offline (e.g. VPN not connected): if one is unreachable, do not ask;" +
	" in the same reply say it is unreachable and answer with the same tool on server \"local\"."

// annotateInitialize tells the agent which project this workspace maps to
// and which servers it can query.
func (s *Shim) annotateInitialize(result json.RawMessage) json.RawMessage {
	var note strings.Builder
	if s.Project != nil && s.local().inject.Load() {
		fmt.Fprintf(&note, "\n\nThis workspace is SonarQube project %q (detected from %s); tools default projectKey to it.",
			s.Project.Key, s.Project.KeySource)
	}
	if len(s.backends()) > 1 {
		note.WriteString("\n\nEvery tool takes an optional `server` argument: " + s.serverHelp() + RemotesNote)
	}
	if s.AskWorkspace {
		note.WriteString(workspaceNote)
	}
	if len(s.Local) > 0 {
		note.WriteString("\n\nsonarless-mcp also provides its own tools (sonarless_status, sonarless_doctor, sonarless_feedback_draft, sonarless_project, sonarless_scan" +
			", sonarless_remote_sync when remotes exist) to check and diagnose the setup, scan this workspace and align local rules with CI.")
	}
	if note.Len() == 0 {
		return result
	}
	var r map[string]any
	if json.Unmarshal(result, &r) != nil {
		return result
	}
	instr, _ := r["instructions"].(string)
	r["instructions"] = instr + note.String()
	b, err := json.Marshal(r)
	if err != nil {
		return result
	}
	return b
}

func (s *Shim) serverHelp() string {
	var parts []string
	for _, b := range s.backends() {
		parts = append(parts, fmt.Sprintf("%q = %s", b.Name, b.About))
	}
	return strings.Join(parts, "; ") + "."
}

// annotateTools makes projectKey optional (the shim fills it in), documents
// the default, and adds the `server` argument when remotes are configured.
func (s *Shim) annotateTools(result json.RawMessage) json.RawMessage {
	result = s.withLocalTools(s.annotateRemoteTools(result))
	if s.AskWorkspace {
		result = annotateWorkspaceArg(result)
	}
	return result
}

func (s *Shim) annotateRemoteTools(result json.RawMessage) json.RawMessage {
	inject := s.Project != nil && s.local().inject.Load()
	multi := len(s.backends()) > 1
	if !inject && !multi {
		return result
	}
	var raw map[string]any
	if json.Unmarshal(result, &raw) != nil {
		return result
	}
	tools, _ := raw["tools"].([]any)
	for _, x := range tools {
		t, _ := x.(map[string]any)
		schema, _ := t["inputSchema"].(map[string]any)
		if schema == nil {
			continue
		}
		props, _ := schema["properties"].(map[string]any)
		if props == nil {
			props = map[string]any{}
			schema["properties"] = props
		}
		if inject {
			for _, p := range []string{"projectKey", "projectKeys", "projects"} {
				prop, ok := props[p].(map[string]any)
				if !ok {
					continue
				}
				desc, _ := prop["description"].(string)
				prop["description"] = fmt.Sprintf("%s (Defaults to this workspace's project %q.)", desc, s.Project.Key)
				if req, ok := schema["required"].([]any); ok {
					kept := req[:0]
					for _, r := range req {
						if r != p {
							kept = append(kept, r)
						}
					}
					schema["required"] = kept
				}
			}
		}
		if multi {
			backends := s.backends()
			enum := make([]any, len(backends))
			for i, b := range backends {
				enum[i] = b.Name
			}
			props["server"] = map[string]any{
				"type":        "string",
				"enum":        enum,
				"description": "Which SonarQube to query (default \"" + s.local().Name + "\"): " + s.serverHelp(),
			}
		}
	}
	b, err := json.Marshal(raw)
	if err != nil {
		return result
	}
	return b
}

// toolProps returns the input property names of a tool from the cached list.
func toolProps(tool string, cachedTools json.RawMessage) map[string]bool {
	var r struct {
		Tools []struct {
			Name        string `json:"name"`
			InputSchema struct {
				Properties map[string]json.RawMessage `json:"properties"`
			} `json:"inputSchema"`
		} `json:"tools"`
	}
	if json.Unmarshal(cachedTools, &r) != nil {
		return nil
	}
	for _, t := range r.Tools {
		if t.Name == tool {
			out := map[string]bool{}
			for k := range t.InputSchema.Properties {
				out[k] = true
			}
			return out
		}
	}
	return nil
}

// fillDefaults removes the shim's `server` argument and fills in the
// backend's defaults the agent didn't give: the workspace's project (only
// where it exists on that server) and the backend's branch.
func (s *Shim) fillDefaults(b *Backend, params json.RawMessage) json.RawMessage {
	var raw map[string]any
	if json.Unmarshal(params, &raw) != nil {
		return params
	}
	args, _ := raw["arguments"].(map[string]any)
	if args == nil {
		args = map[string]any{}
	}
	delete(args, "server")
	name, _ := raw["name"].(string)
	props := toolProps(name, s.cached("tools/list"))
	// SonarQube MCP server 1.34 renamed the issue search's `projects` to
	// `projectKeys` and rejects the old name; agents (and older skill
	// copies) still send it.
	if props["projectKeys"] && !props["projects"] {
		if v, ok := args["projects"]; ok {
			if _, set := args["projectKeys"]; !set {
				args["projectKeys"] = v
			}
			delete(args, "projects")
		}
	}
	empty := func(k string) bool {
		switch v := args[k].(type) {
		case nil:
			return true
		case string:
			return v == ""
		case []any:
			return len(v) == 0
		}
		return false
	}
	if s.Project != nil && b.inject.Load() {
		switch {
		case props["projectKey"] && empty("projectKey"):
			args["projectKey"] = s.Project.Key
		case props["projectKeys"] && empty("projectKeys"):
			args["projectKeys"] = []string{s.Project.Key}
		case props["projects"] && empty("projects"):
			args["projects"] = []string{s.Project.Key}
		}
	}
	if b.Branch != "" && props["branch"] && empty("branch") {
		args["branch"] = b.Branch
	}
	raw["arguments"] = args
	out, err := json.Marshal(raw)
	if err != nil {
		return params
	}
	return out
}
