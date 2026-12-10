package mcp

import (
	"encoding/json"
	"fmt"
	"sort"
	"strings"
)

// The SonarQube MCP tools reject any argument their inputSchema doesn't
// declare, and any value of the wrong JSON type, with a validator message
// agents misread. Agents keep sending the same few shapes: an older or Web
// API name (`projects`, `sinceLeakPeriod`, `ps`), an array as a JSON-encoded
// or comma-separated string, a boolean or number as a string. The shim
// rewrites those against the tool's own schema before either engine sees the
// call; a call the schema already accepts is forwarded unchanged.

// propSpec is the part of a property's JSON schema the normalizer reads.
type propSpec struct {
	Type  string    `json:"type"`
	Enum  []string  `json:"enum"`
	Items *propSpec `json:"items"`
}

// toolSpec is one tool's inputSchema.
type toolSpec struct {
	Properties           map[string]*propSpec `json:"properties"`
	AdditionalProperties *bool                `json:"additionalProperties"`
}

// closed reports whether the server rejects undeclared arguments.
func (t *toolSpec) closed() bool {
	return t.AdditionalProperties != nil && !*t.AdditionalProperties
}

func (t *toolSpec) names() []string {
	out := make([]string, 0, len(t.Properties))
	for k := range t.Properties {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

// toolSchema returns a tool's input schema from the cached tools/list.
func toolSchema(tool string, cachedTools json.RawMessage) *toolSpec {
	var r struct {
		Tools []struct {
			Name        string   `json:"name"`
			InputSchema toolSpec `json:"inputSchema"`
		} `json:"tools"`
	}
	if json.Unmarshal(cachedTools, &r) != nil {
		return nil
	}
	for _, t := range r.Tools {
		if t.Name == tool {
			spec := t.InputSchema
			if spec.Properties == nil {
				spec.Properties = map[string]*propSpec{}
			}
			return &spec
		}
	}
	return nil
}

// aliases lists, for each name a tool may declare, other names agents send
// for it: older MCP server names, SonarQube Web API names and near misses.
// An alias is used only when the tool doesn't declare it and declares the
// name it stands for.
var aliases = map[string][]string{
	"projectKeys":             {"projects", "projectKey", "project", "componentKeys", "components"},
	"projects":                {"projectKeys", "projectKey", "project", "componentKeys", "components"},
	"projectKey":              {"projectKeys", "projects", "project", "component", "componentKey"},
	"inNewCodePeriod":         {"sinceLeakPeriod", "newCode", "onlyNewCode", "inNewCode"},
	"sinceLeakPeriod":         {"inNewCodePeriod", "newCode", "onlyNewCode", "inNewCode"},
	"issueKey":                {"issueKeys", "issues", "issue"},
	"hotspotKeys":             {"hotspotKey", "hotspots", "hotspot"},
	"hotspotKey":              {"hotspotKeys", "hotspot"},
	"severities":              {"severity", "impactSeverities", "impactSeverity"},
	"issueStatuses":           {"issueStatus", "statuses", "status"},
	"impactSoftwareQualities": {"impactSoftwareQuality", "softwareQualities", "softwareQuality", "qualities"},
	"metricKeys":              {"metricKey", "metrics", "metric"},
	"pageIndex":               {"page", "p"},
	"pageSize":                {"ps", "limit", "size"},
	"pullRequest":             {"pullRequestKey", "pullRequestId", "pr"},
	"files":                   {"fileKeys", "file", "fileKey"},
	"tags":                    {"tag"},
	"q":                       {"query", "search"},
	"branch":                  {"branchName"},
}

// toolAliases are aliases for one tool only, where a name means something
// different elsewhere (`key` is a rule, an issue or a file).
var toolAliases = map[string]map[string]string{
	"show_rule":                 {"rule": "key", "ruleKey": "key"},
	"change_sonar_issue_status": {"issue": "key", "issueKey": "key", "transition": "status"},
	"get_file_coverage_details": {"component": "key", "componentKey": "key", "file": "key", "fileKey": "key"},
	"get_duplications":          {"component": "key", "componentKey": "key", "file": "key", "fileKey": "key"},
}

// droppable are legacy arguments that narrow a search; on a tool with no
// equivalent they are dropped with a note rather than failing the call.
var droppable = map[string]bool{
	"sinceLeakPeriod": true, "inNewCodePeriod": true, "newCode": true, "onlyNewCode": true, "inNewCode": true,
}

// target returns the declared name an undeclared argument stands for.
func (t *toolSpec) target(tool, name string) string {
	if to, ok := toolAliases[tool][name]; ok && t.Properties[to] != nil {
		return to
	}
	for _, to := range sortedAliasTargets {
		if t.Properties[to] == nil {
			continue
		}
		for _, a := range aliases[to] {
			if a == name {
				return to
			}
		}
	}
	return ""
}

// sortedAliasTargets fixes the lookup order of aliases.
var sortedAliasTargets = func() []string {
	out := make([]string, 0, len(aliases))
	for k := range aliases {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}()

// argError is a call the shim refuses before forwarding: the agent can fix it.
type argError string

func (e argError) Error() string { return string(e) }

// normalizeArgs rewrites args in place to the tool's schema. It reports
// whether anything changed and notes to show the agent with the result.
func normalizeArgs(tool string, spec *toolSpec, args map[string]any) (changed bool, notes []string, err error) {
	if spec == nil {
		return false, nil, nil
	}
	keys := make([]string, 0, len(args))
	for k := range args {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	var unknown []string
	for _, k := range keys {
		if spec.Properties[k] != nil {
			continue
		}
		to := spec.target(tool, k)
		switch {
		case to != "":
			if _, set := args[to]; set {
				notes = append(notes, fmt.Sprintf("ignored %q: %q is the same argument and was given too.", k, to))
			} else {
				args[to] = args[k]
				notes = append(notes, fmt.Sprintf("read %q as %q; %s takes %q.", k, to, tool, to))
			}
			delete(args, k)
			changed = true
		case !spec.closed():
			// The server accepts arguments it doesn't declare: pass it on.
		case droppable[k]:
			delete(args, k)
			changed = true
			notes = append(notes, fmt.Sprintf("ignored %q: %s has no new-code filter.", k, tool))
		default:
			unknown = append(unknown, k)
		}
	}
	if len(unknown) > 0 {
		return changed, nil, argError(fmt.Sprintf("%s has no argument %s. Its arguments are: %s.",
			tool, quoteList(unknown), strings.Join(spec.names(), ", ")))
	}
	for _, k := range sortedKeys(args) {
		p := spec.Properties[k]
		if p == nil {
			continue
		}
		if v, ok := coerce(p, args[k]); ok {
			args[k] = v
			changed = true
		}
	}
	return changed, notes, nil
}

func sortedKeys(m map[string]any) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func quoteList(xs []string) string {
	q := make([]string, len(xs))
	for i, x := range xs {
		q[i] = fmt.Sprintf("%q", x)
	}
	return strings.Join(q, ", ")
}

// coerce converts a value of the wrong JSON type to the property's type when
// the intent is unambiguous; ok is false when v is left as it is.
func coerce(p *propSpec, v any) (any, bool) {
	switch p.Type {
	case "array":
		var items []any
		switch x := v.(type) {
		case []any:
			items = x
		case string:
			items = splitList(x)
		case json.Number, bool, float64:
			items = []any{x}
		default:
			return nil, false
		}
		changed := false
		if _, isArr := v.([]any); !isArr {
			changed = true
		}
		if p.Items != nil {
			for i, it := range items {
				if s, ok := it.(string); ok {
					if fixed, ok := enumCase(p.Items.Enum, s); ok {
						items[i] = fixed
						changed = true
					}
				}
			}
		}
		return items, changed
	case "string":
		switch x := v.(type) {
		case []any:
			if len(x) == 1 {
				if s, ok := x[0].(string); ok {
					return enumOr(p.Enum, s), true
				}
			}
		case string:
			if one, ok := singleton(x); ok {
				return enumOr(p.Enum, one), true
			}
			if fixed, ok := enumCase(p.Enum, x); ok {
				return fixed, true
			}
		case json.Number:
			return x.String(), true
		}
	case "boolean":
		if s, ok := v.(string); ok {
			switch strings.ToLower(strings.TrimSpace(s)) {
			case "true":
				return true, true
			case "false":
				return false, true
			}
		}
	case "number", "integer":
		if s, ok := v.(string); ok {
			n := json.Number(strings.TrimSpace(s))
			if _, err := n.Float64(); err == nil {
				return n, true
			}
		}
	}
	return nil, false
}

// splitList reads an array sent as a string: a JSON array, else a comma list.
func splitList(s string) []any {
	t := strings.TrimSpace(s)
	if strings.HasPrefix(t, "[") {
		var xs []any
		if json.Unmarshal([]byte(t), &xs) == nil {
			return xs
		}
	}
	out := []any{}
	for _, part := range strings.Split(t, ",") {
		if part = strings.Trim(strings.TrimSpace(part), `"'`); part != "" {
			out = append(out, part)
		}
	}
	return out
}

// singleton unwraps a JSON array of one string sent as a string.
func singleton(s string) (string, bool) {
	t := strings.TrimSpace(s)
	if !strings.HasPrefix(t, "[") {
		return "", false
	}
	var xs []string
	if json.Unmarshal([]byte(t), &xs) != nil || len(xs) != 1 {
		return "", false
	}
	return xs[0], true
}

// enumCase matches s to an enum value ignoring case, when s isn't one already.
func enumCase(enum []string, s string) (string, bool) {
	if len(enum) == 0 || oneOfStr(s, enum) {
		return "", false
	}
	for _, e := range enum {
		if strings.EqualFold(e, strings.TrimSpace(s)) {
			return e, true
		}
	}
	return "", false
}

func enumOr(enum []string, s string) string {
	if fixed, ok := enumCase(enum, s); ok {
		return fixed
	}
	return s
}

func oneOfStr(s string, xs []string) bool {
	for _, x := range xs {
		if x == s {
			return true
		}
	}
	return false
}
