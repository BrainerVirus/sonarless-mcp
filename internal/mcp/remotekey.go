package mcp

import (
	"context"
	"encoding/json"
	"fmt"
	"path/filepath"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/project"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// remoteRecheck is how often a workspace project not found on a remote is
// looked up again; each lookup may list the remote's projects, so it is
// rarer than projectRecheck.
const remoteRecheck = 5 * time.Minute

// projectKey is the workspace project's key on this server.
func (b *Backend) projectKey(p *project.Project) string {
	if k, _ := b.key.Load().(string); k != "" {
		return k
	}
	return p.Key
}

// resolveProject finds the workspace project on a remote: the saved key
// (remote sync --key), the detected key, or the only strong match among the
// remote's projects (remote.Match), which is then announced once.
func (b *Backend) resolveProject(ctx context.Context, p *project.Project) {
	c := sonar.NewToken(b.APIURL, b.currentToken())
	res, err := remote.Resolve(ctx, c, b.KeyMap[p.Key], p.Key, dirName(p))
	b.checked.Store(time.Now().UnixNano())
	if err != nil || res.Key == "" {
		b.inject.Store(false)
		return
	}
	b.key.Store(res.Key)
	b.inject.Store(true)
	switch {
	case res.Found == remote.FoundMatched:
		b.note.Store(fmt.Sprintf("note: server %q has no project %q (this workspace's key, from %s); tools default to its "+
			"only close match %q there. If that is wrong, pass projectKey; the user can save the right key with "+
			"`sonarless-mcp remote sync %s --key <key>`.", b.Name, p.Key, p.KeySource, res.Key, b.Name))
	case res.MappedMissing != "":
		b.note.Store(fmt.Sprintf("note: the saved key %q is no longer on server %q; using %q.", res.MappedMissing, b.Name, res.Key))
	}
}

func dirName(p *project.Project) string {
	if p == nil || p.Root == "" {
		return ""
	}
	return filepath.Base(p.Root)
}

// remoteNotes adds sonarless-mcp's notes to a remote tool call's reply: a
// pending note (a key picked by closest match), and, when the call failed
// on a project key the remote doesn't know, the closest keys it does know.
// They go into the reply (and the log), never to stdout on their own.
func (s *Shim) remoteNotes(ctx context.Context, b *Backend, req message, replies []message) {
	for i := range replies {
		r := &replies[i]
		if string(r.ID) != string(req.ID) {
			continue
		}
		var texts []string
		if n, _ := b.note.Swap("").(string); n != "" {
			texts = append(texts, n)
			if s.Log != nil {
				fmt.Fprintf(s.Log, "sonarless-mcp: %s\n", n)
			}
		}
		if failed(*r) {
			if h := s.projectHint(ctx, b, req.Params); h != "" {
				texts = append(texts, h)
			}
		}
		for _, t := range texts {
			appendText(r, "sonarless-mcp: "+t)
		}
	}
}

// failed reports a JSON-RPC error or a tool result with isError.
func failed(m message) bool {
	if m.Error != nil {
		return true
	}
	var r struct {
		IsError bool `json:"isError"`
	}
	return json.Unmarshal(m.Result, &r) == nil && r.IsError
}

// appendText adds text to a reply: to the error message, or as one more
// content item of the tool result.
func appendText(m *message, text string) {
	if m.Error != nil {
		m.Error.Message += "\n\n" + text
		return
	}
	var r map[string]any
	if json.Unmarshal(m.Result, &r) != nil {
		return
	}
	content, _ := r["content"].([]any)
	r["content"] = append(content, map[string]any{"type": "text", "text": text})
	if b, err := json.Marshal(r); err == nil {
		m.Result = b
	}
}

// projectHint explains a failed call whose project key (given, or the
// workspace's when it wasn't defaulted) is not on the remote, naming the
// closest keys there; "" when the key exists or can't be checked.
func (s *Shim) projectHint(ctx context.Context, b *Backend, params json.RawMessage) string {
	var p struct {
		Arguments map[string]any `json:"arguments"`
	}
	_ = json.Unmarshal(params, &p)
	var keys []string
	if k, _ := p.Arguments["projectKey"].(string); k != "" {
		keys = append(keys, k)
	}
	for _, name := range []string{"projectKeys", "projects"} {
		list, _ := p.Arguments[name].([]any)
		for _, x := range list {
			if k, _ := x.(string); k != "" {
				keys = append(keys, k)
			}
		}
	}
	if len(keys) == 0 && s.Project != nil && !b.inject.Load() {
		keys = []string{s.Project.Key}
	}
	ctx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	c := sonar.NewToken(b.APIURL, b.currentToken())
	for _, k := range keys[:min(len(keys), 3)] {
		ok, err := c.HasProject(ctx, k)
		if err != nil || ok {
			continue
		}
		sugg, err := remote.Suggest(ctx, c, k, dirName(s.Project))
		if err != nil {
			return ""
		}
		text := remote.NotFound(b.Name, k, remote.Resolution{Suggestions: sugg}) + ". Pass the right one as projectKey"
		if s.Project != nil {
			text += fmt.Sprintf("; to make it this workspace's default on %s, the user runs `sonarless-mcp remote sync %s --key <key>`"+
				" (or sonarless_remote_sync with key)", b.Name, b.Name)
		}
		return text + "."
	}
	return ""
}
