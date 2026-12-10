package mcp

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"strings"
)

// issueSearchTool passes its projectKeys and files together as the
// `components` of SonarQube's /api/issues/search, which answers 400 ("All
// components must have the same qualifier, found UTS,FIL,TRK") when they mix
// a project (TRK), source files (FIL) and test files (UTS). The shim then
// searches each component on its own and merges the pages.
const issueSearchTool = "search_sonar_issues_in_projects"

// maxSplit caps the searches one call fans out to.
const maxSplit = 50

// splitNote tells the agent why the result came from several searches.
const splitNote = "SonarQube can't search a project, source files and test files in one query, so each was searched on its own" +
	" and the results merged in the order given."

// scopeFilesOnly drops project keys that only scope the files given with
// them (every project has a file "<project>:<path>"): with files, a project
// in the same query means "all of it" to SonarQube and mixes qualifiers.
func scopeFilesOnly(args map[string]any) bool {
	files := stringList(args["files"])
	if len(files) == 0 {
		return false
	}
	for _, k := range []string{"projectKeys", "projects"} {
		projects := stringList(args[k])
		if len(projects) == 0 {
			continue
		}
		for _, p := range projects {
			scoped := false
			for _, f := range files {
				if strings.HasPrefix(f, p+":") {
					scoped = true
					break
				}
			}
			if !scoped {
				return false
			}
		}
		delete(args, k)
		return true
	}
	return false
}

func stringList(v any) []string {
	xs, _ := v.([]any)
	var out []string
	for _, x := range xs {
		if s, ok := x.(string); ok && strings.TrimSpace(s) != "" {
			out = append(out, s)
		}
	}
	return out
}

// callTool forwards a tools/call; an issue search SonarQube refuses for
// mixing component kinds is answered by one search per component.
func (s *Shim) callTool(ctx context.Context, b *Backend, msg message) ([]message, error) {
	replies, err := s.forward(ctx, b, msg)
	if err != nil {
		return replies, err
	}
	var p struct {
		Name      string          `json:"name"`
		Arguments json.RawMessage `json:"arguments"`
	}
	if json.Unmarshal(msg.Params, &p) != nil || p.Name != issueSearchTool {
		return replies, nil
	}
	for _, r := range replies {
		if string(r.ID) != string(msg.ID) || r.Error != nil {
			continue
		}
		text, isErr := resultText(r.Result)
		if isErr && (strings.Contains(text, "must have the same qualifier") ||
			strings.Contains(text, "requires exactly one project key or file")) {
			if split, ok, err := s.splitIssues(ctx, b, msg, p.Name, p.Arguments); ok || err != nil {
				return split, err
			}
		}
	}
	return replies, nil
}

// resultText returns a tool result's first text and its isError flag.
func resultText(result json.RawMessage) (string, bool) {
	var r struct {
		Content []struct {
			Text string `json:"text"`
		} `json:"content"`
		IsError bool `json:"isError"`
	}
	if json.Unmarshal(result, &r) != nil || len(r.Content) == 0 {
		return "", r.IsError
	}
	return r.Content[0].Text, r.IsError
}

type issuePage struct {
	Issues []json.RawMessage `json:"issues"`
	Paging struct {
		PageIndex int `json:"pageIndex"`
		PageSize  int `json:"pageSize"`
		Total     int `json:"total"`
	} `json:"paging"`
}

// splitIssues runs the search once per project and file and returns the
// requested page of their concatenation. ok is false when there is nothing
// to split (one component), so the original answer stands.
func (s *Shim) splitIssues(ctx context.Context, b *Backend, msg message, tool string, rawArgs json.RawMessage) ([]message, bool, error) {
	args := map[string]any{}
	dec := json.NewDecoder(bytes.NewReader(rawArgs))
	dec.UseNumber()
	if dec.Decode(&args) != nil {
		return nil, false, nil
	}
	type group struct{ arg, key string }
	var groups []group
	for _, k := range []string{"projectKeys", "projects", "files"} {
		for _, v := range stringList(args[k]) {
			groups = append(groups, group{k, v})
		}
		delete(args, k)
	}
	if len(groups) < 2 {
		return nil, false, nil
	}
	fail := func(text string) ([]message, bool, error) {
		res := toolErrorResult(text)
		return []message{{JSONRPC: "2.0", ID: msg.ID, Result: res}}, true, nil
	}
	if len(groups) > maxSplit {
		return fail(fmt.Sprintf("SonarQube can't search a project, source files and test files in one query, and %d is too many"+
			" to search one by one (at most %d): pass fewer files per call, or only projectKeys.", len(groups), maxSplit))
	}
	pageIndex, pageSize := intArg(args["pageIndex"], 1), intArg(args["pageSize"], 0)
	if pageIndex < 1 {
		pageIndex = 1
	}
	pages := map[[2]int]*issuePage{} // (group, page) -> answer
	get := func(g, page int) (*issuePage, []message, error) {
		if p, ok := pages[[2]int{g, page}]; ok {
			return p, nil, nil
		}
		a := map[string]any{}
		for k, v := range args {
			a[k] = v
		}
		a[groups[g].arg] = []any{groups[g].key}
		a["pageIndex"] = page
		if pageSize > 0 {
			a["pageSize"] = pageSize
		}
		params, _ := json.Marshal(map[string]any{"name": tool, "arguments": a})
		replies, err := s.forward(ctx, b, message{JSONRPC: "2.0", ID: msg.ID, Method: msg.Method, Params: params})
		if err != nil {
			return nil, nil, err
		}
		for _, r := range replies {
			if string(r.ID) != string(msg.ID) {
				continue
			}
			if r.Error != nil {
				return nil, []message{r}, nil
			}
			text, isErr := resultText(r.Result)
			var p issuePage
			if isErr || json.Unmarshal([]byte(text), &p) != nil {
				res := toolErrorResult(fmt.Sprintf("searching %s on its own: %s", groups[g].key, text))
				return nil, []message{{JSONRPC: "2.0", ID: msg.ID, Result: res}}, nil
			}
			pages[[2]int{g, page}] = &p
			return &p, nil, nil
		}
		res := toolErrorResult("the SonarQube MCP server returned no answer for this request")
		return nil, []message{{JSONRPC: "2.0", ID: msg.ID, Result: res}}, nil
	}

	// First pages: each component's total, and the page size in effect.
	totals := make([]int, len(groups))
	total, size := 0, pageSize
	for g := range groups {
		p, stop, err := get(g, 1)
		if err != nil || stop != nil {
			return stop, true, err
		}
		totals[g] = p.Paging.Total
		total += p.Paging.Total
		if size == 0 {
			size = p.Paging.PageSize
		}
	}
	if size <= 0 {
		size = 100 // SonarQube's default
	}
	start, end := (pageIndex-1)*size, pageIndex*size
	issues := []json.RawMessage{}
	offset := 0
	for g := range groups {
		lo, hi := max(start, offset)-offset, min(end, offset+totals[g])-offset
		offset += totals[g]
		for i := lo; i < hi; {
			page := i/size + 1
			p, stop, err := get(g, page)
			if err != nil || stop != nil {
				return stop, true, err
			}
			first := (page - 1) * size
			if i-first >= len(p.Issues) {
				break // fewer issues than the total promised (changed meanwhile)
			}
			take := p.Issues[i-first:]
			if n := hi - i; len(take) > n {
				take = take[:n]
			}
			issues = append(issues, take...)
			i += len(take)
		}
	}
	var out issuePage
	out.Issues = issues
	out.Paging.PageIndex, out.Paging.PageSize, out.Paging.Total = pageIndex, size, total
	var text bytes.Buffer
	enc := json.NewEncoder(&text)
	enc.SetEscapeHTML(false)
	_ = enc.Encode(out)
	res, _ := json.Marshal(map[string]any{
		"content": []map[string]string{{"type": "text", "text": strings.TrimSuffix(text.String(), "\n")}},
		"isError": false,
	})
	res = withNotes(res, []string{splitNote})
	return []message{{JSONRPC: "2.0", ID: msg.ID, Result: res}}, true, nil
}

func intArg(v any, def int) int {
	switch x := v.(type) {
	case json.Number:
		if f, err := x.Float64(); err == nil {
			return int(f)
		}
	case float64:
		return int(x)
	case int:
		return x
	}
	return def
}

// withNotes adds the shim's notes to a tool result as one more text item.
func withNotes(result json.RawMessage, notes []string) json.RawMessage {
	if len(notes) == 0 {
		return result
	}
	var r map[string]any
	if json.Unmarshal(result, &r) != nil || r == nil {
		return result
	}
	content, _ := r["content"].([]any)
	r["content"] = append(content, map[string]any{"type": "text", "text": "sonarless-mcp: " + strings.Join(notes, " ")})
	b, err := json.Marshal(r)
	if err != nil {
		return result
	}
	return b
}
