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
	b.found.Store(res.Found)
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
		fail := failed(*r)
		if fail {
			n, refound := s.recheckKey(ctx, b, req.Params)
			if n != "" {
				texts = append(texts, n)
			}
			if h := s.projectHint(ctx, b, req.Params); h != "" && !refound {
				texts = append(texts, h)
			}
		}
		if fail {
			// Before the raw "Error 404 on <url>": a client or an agent that
			// shortens a long error still reads why it failed.
			for i := len(texts) - 1; i >= 0; i-- {
				prependText(r, "sonarless-mcp: "+texts[i])
			}
			continue
		}
		for _, t := range texts {
			appendText(r, "sonarless-mcp: "+t)
		}
	}
}

// recheckKey handles a failed call on the key this session found for the
// workspace (not one the user saved): when the remote no longer has it, the
// key is dropped and the project resolved once more, on a fresh project
// list. It says what happened ("" when the key still exists, was saved, or
// wasn't used) and whether a new default was found.
func (s *Shim) recheckKey(ctx context.Context, b *Backend, params json.RawMessage) (string, bool) {
	if s.Project == nil || !b.inject.Load() {
		return "", false
	}
	if found, _ := b.found.Load().(string); found == remote.FoundMapped {
		return "", false
	}
	old := b.projectKey(s.Project)
	var p struct {
		Arguments map[string]any `json:"arguments"`
	}
	_ = json.Unmarshal(params, &p)
	used := false
	for _, name := range []string{"projectKey", "projectKeys", "projects"} {
		switch v := p.Arguments[name].(type) {
		case string:
			used = used || v == old
		case []any:
			for _, x := range v {
				used = used || x == old
			}
		}
	}
	if !used {
		return "", false
	}
	ctx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()
	c := sonar.NewToken(b.APIURL, b.currentToken())
	if ok, err := c.HasProject(ctx, old); err != nil || ok {
		return "", false
	}
	if !b.key.CompareAndSwap(old, "") { // another call already dropped it
		return "", false
	}
	b.inject.Store(false)
	b.found.Store("")
	remote.ForgetProjects(c)
	b.resolveProject(ctx, s.Project)
	text := fmt.Sprintf("%q is no longer on server %q", old, b.Name)
	if !b.inject.Load() {
		return text + "; projectKey is no longer filled in for this workspace there.", false
	}
	if n, _ := b.note.Swap("").(string); n != "" {
		return text + "; " + n, true
	}
	return fmt.Sprintf("%s; tools now default to %q there.", text, b.projectKey(s.Project)), true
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

// prependText puts text first in a reply: before the error message, or as
// the first content item of the tool result.
func prependText(m *message, text string) {
	if m.Error != nil {
		m.Error.Message = text + "\n\n" + m.Error.Message
		return
	}
	var r map[string]any
	if json.Unmarshal(m.Result, &r) != nil {
		return
	}
	content, _ := r["content"].([]any)
	r["content"] = append([]any{map[string]any{"type": "text", "text": text}}, content...)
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
