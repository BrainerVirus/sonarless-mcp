package mcp

import (
	"bytes"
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

// fillDefaults removes the shim's `server` argument, normalizes the
// arguments to the tool's schema (see normalizeArgs) and fills in the
// backend's defaults the agent didn't give: the workspace's project (only
// where it exists on that server) and the backend's branch. A call that
// needs none of that is returned byte for byte; notes go to the agent with
// the result, and an argError fails the call before it is sent.
func (s *Shim) fillDefaults(b *Backend, params json.RawMessage) (json.RawMessage, []string, error) {
	var raw map[string]json.RawMessage
	if json.Unmarshal(params, &raw) != nil {
		return params, nil, nil
	}
	var name string
	_ = json.Unmarshal(raw["name"], &name)
	args := map[string]any{}
	if a := raw["arguments"]; len(a) > 0 && string(a) != "null" {
		dec := json.NewDecoder(bytes.NewReader(a))
		dec.UseNumber()
		if dec.Decode(&args) != nil || args == nil {
			return params, nil, nil
		}
	}
	_, changed := args["server"]
	delete(args, "server")
	spec := toolSchema(name, s.cached("tools/list"))
	fixed, notes, err := normalizeArgs(name, spec, args)
	if err != nil {
		return nil, nil, err
	}
	changed = changed || fixed
	props := map[string]bool{}
	if spec != nil {
		for k := range spec.Properties {
			props[k] = true
		}
	}
	if name == issueSearchTool && scopeFilesOnly(args) {
		changed = true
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
	set := func(k string, v any) { args[k] = v; changed = true }
	if s.Project != nil && b.inject.Load() {
		key := b.projectKey(s.Project)
		switch {
		case props["projectKey"] && empty("projectKey"):
			set("projectKey", key)
		case !empty("files"):
			// Files already name their project; adding it would mix qualifiers.
		case props["projectKeys"] && empty("projectKeys"):
			set("projectKeys", []any{key})
		case props["projects"] && empty("projects"):
			set("projects", []any{key})
		}
	}
	if b.Branch != "" && props["branch"] && empty("branch") {
		set("branch", b.Branch)
	}
	if !changed {
		return params, notes, nil
	}
	a, err := json.Marshal(args)
	if err != nil {
		return params, notes, nil
	}
	raw["arguments"] = a
	out, err := json.Marshal(raw)
	if err != nil {
		return params, notes, nil
	}
	return out, notes, nil
}
