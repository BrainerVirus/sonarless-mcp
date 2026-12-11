package cli

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/docker"
	"github.com/BrainerVirus/sonarless-mcp/internal/idle"
	"github.com/BrainerVirus/sonarless-mcp/internal/mcp"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/scan"
	"github.com/BrainerVirus/sonarless-mcp/internal/sonar"
)

// secretsNote tells agents how token-bearing changes are made: by the user
// in a terminal (hidden prompt), never through the chat.
const secretsNote = "Adding a remote or changing its token needs the user's token, so the user runs it in a " +
	"terminal (the token prompt is hidden): `sonarless-mcp remote add <name> --url <url> [--branch <branch>]` or " +
	"`sonarless-mcp remote update <name> --token|--url <url>|--branch <branch>`. Never ask for a token in chat."

// agentTools are sonarless-mcp's own features exposed to AI agents next to
// the SonarQube tools, so an agent can scan, check and sync without knowing
// the CLI.
func agentTools(e *env) []mcp.LocalTool {
	if !e.cfg.Bool(config.AgentTools) {
		return nil
	}
	rs, _ := remote.Load(e.cfg)
	remoteNames := make([]any, len(rs))
	for i, r := range rs {
		remoteNames[i] = r.Name
	}
	tools := []mcp.LocalTool{
		{
			Name: "sonarless_status",
			Description: "sonarless-mcp status: the local SonarQube and MCP containers and the remote MCP containers " +
				"(with memory in use), the gateway and its workspace sessions, running stdio bridges and scans, " +
				"configured remote SonarQube servers (and whether they are reachable right now), idle auto-stop and " +
				"version. Use it to diagnose problems, before starting a scan, or before suggesting remote changes.",
			Run: func(ctx context.Context, _ map[string]any) (string, bool) { return statusText(ctx, e), false },
		},
		{
			Name: "sonarless_doctor",
			Description: "sonarless-mcp doctor (read-only): checks the install, docker, containers, ports, gateway, " +
				"stdio bridges, tokens, remotes, the agent skill and each AI client's entry, and returns JSON: " +
				"checks [{id, status pass|warn|fail, summary, fix}] and overall. Use it when a tool fails or the setup " +
				"seems broken; give the user each fix command (`sonarless-mcp doctor --fix` applies the safe ones).",
			Run: func(ctx context.Context, _ map[string]any) (string, bool) { return doctorJSON(ctx, e), false },
		},
		{
			Name: "sonarless_feedback_draft",
			Description: "Draft a GitHub issue about sonarless-mcp (bug, question or idea) with the doctor report, scrubbed " +
				"of paths, user and host names, remote URLs and tokens. It never posts: it returns the draft and the " +
				"`sonarless-mcp feedback` command the user runs to send it. Offer it when doctor points at a bug, and " +
				"only with the user's yes. A security problem gets the private advisory link instead.",
			InputSchema: map[string]any{"type": "object", "required": []any{"title"}, "properties": map[string]any{
				"kind":     map[string]any{"type": "string", "enum": []any{"bug", "question", "idea", "security"}, "description": "Default bug."},
				"title":    map[string]any{"type": "string", "description": "Short issue title."},
				"actual":   map[string]any{"type": "string", "description": "What happened (bug), or the question or idea in detail."},
				"expected": map[string]any{"type": "string", "description": "What should have happened (bug)."},
			}},
			Run: func(ctx context.Context, args map[string]any) (string, bool) { return feedbackDraftText(ctx, e, args) },
		},
		{
			Name: "sonarless_project",
			Description: "How sonarless-mcp sees this workspace: SonarQube project key and name, where they were " +
				"detected (sonar-project.properties, pom.xml, Gradle, CI pipeline, ...), the scanner it would use, " +
				"and which servers (local, remotes) know the project.",
			Run: func(ctx context.Context, _ map[string]any) (string, bool) { return projectText(ctx, e), false },
		},
		{
			Name: "sonarless_scan",
			Description: "Scan this workspace with the local SonarQube (starting it if needed) and return the " +
				"quality gate result. Takes about 1-5 minutes. Use it after changing code to refresh what the " +
				"SonarQube tools report for server \"local\".",
			InputSchema: map[string]any{"type": "object", "properties": map[string]any{
				"scanner": map[string]any{"type": "string", "enum": []any{"cli", "maven", "gradle", "dotnet"},
					"description": "Override the detected scanner (rarely needed)."},
				"tests": map[string]any{"type": "boolean",
					"description": "Run tests during maven/gradle/dotnet scans (needed for coverage; slower)."},
			}},
			Run: func(ctx context.Context, args map[string]any) (string, bool) { return scanText(ctx, e, args) },
		},
		{
			Name: "sonarless_new_code",
			Description: "What \"new code\" means for a project on a server (read-only): the new code definition in force " +
				"(type, value, inherited or not), the date the new-code measures and the quality gate's new-code " +
				"conditions count from, and the latest analyses with their projectVersion. Use it before planning " +
				"against new_coverage or another new_* measure, or when new-code and overall measures disagree.",
			InputSchema: map[string]any{"type": "object", "properties": map[string]any{
				"server": map[string]any{"type": "string", "enum": append([]any{"local"}, remoteNames...),
					"description": "Default local."},
				"projectKey": map[string]any{"type": "string", "description": "Default: this workspace's project."},
				"branch":     map[string]any{"type": "string", "description": "Default: the main branch (a remote's default branch)."},
			}},
			Run: func(ctx context.Context, args map[string]any) (string, bool) { return newCodeText(ctx, e, args) },
		},
	}
	if len(rs) > 0 {
		tools = append(tools, mcp.LocalTool{
			Name: "sonarless_remote_sync",
			Description: "Make local scans judge this project like a remote server (typically CI): copy its quality " +
				"gate, the rule sets the project uses there and its new-code definition to the local server. Run " +
				"sonarless_scan afterwards to see the project through the remote's rules.",
			InputSchema: map[string]any{"type": "object", "required": []any{"remote"}, "properties": map[string]any{
				"remote": map[string]any{"type": "string", "enum": remoteNames, "description": "Remote to copy from."},
				"key": map[string]any{"type": "string", "description": "The project's key on the remote, only when it " +
					"differs from this workspace's (e.g. a 'not on server' error listed it); saved for later calls."},
			}},
			Run: func(ctx context.Context, args map[string]any) (string, bool) { return syncText(ctx, e, args) },
		})
	}
	return tools
}

func statusText(ctx context.Context, e *env) string {
	var b strings.Builder
	fmt.Fprintf(&b, "sonarless-mcp %s\n", version)
	r := collectStatus(ctx, e, docker.Available(ctx))
	if r.Docker != "" {
		fmt.Fprintf(&b, "docker: %s\n", r.Docker)
	}
	fmt.Fprintf(&b, "mcp engine: %s\n", r.Engine)
	labels := map[string]string{"server": "local server", "mcp": "local mcp"}
	for _, c := range r.Containers {
		label := labels[c.Role]
		if label == "" {
			label = c.Role + " mcp " + c.Name
		}
		state := c.State
		switch {
		case state == "absent":
			state = "not created yet (starts on first use)"
		case c.Memory != "":
			state += ", " + c.Memory + " memory"
		}
		if c.URL != "" {
			state += " (" + c.URL + ")"
		}
		// One line per container keeps the agent status compact.
		if c.Role == "server" && r.ServerAOT != "" {
			state += "; JDK AOT caches (faster restart): " + r.ServerAOT
		}
		fmt.Fprintf(&b, "%s: %s\n", label, state)
	}
	if r.AppCDS != nil {
		fmt.Fprintf(&b, "local mcp class-data archive (AppCDS, faster start): %s\n", cdsLine(r.AppCDS))
	}
	if g := r.Gateway; !g.Running {
		fmt.Fprintf(&b, "gateway: not running (port %d)\n", g.Port)
	} else {
		sessions := slices.Clone(g.Sessions)
		slices.SortStableFunc(sessions, func(a, b mcp.GatewaySession) int { return b.LastRequest.Compare(a.LastRequest) })
		ws := make([]string, len(sessions))
		for i, s := range sessions {
			ws[i] = fmt.Sprintf("%s (last request %s ago)", orNone(s.Workspace), since(s.LastRequest))
		}
		fmt.Fprintf(&b, "gateway: running on port %d, pid %d, up %s; %d session(s)", g.Port, g.PID, orDash(g.Uptime), len(ws))
		if len(ws) > 0 {
			b.WriteString(": " + strings.Join(capList(ws), "; "))
		}
		b.WriteString("\n")
	}
	bridges := make([]string, len(r.Shims))
	for i, p := range r.Shims {
		bridges[i] = fmt.Sprintf("pid %d %s", p.PID, orNone(p.Workspace))
	}
	fmt.Fprintf(&b, "stdio bridges: %d%s\n", len(bridges), listSuffix(bridges))
	scans := make([]string, len(r.Scans))
	for i, p := range r.Scans {
		scans[i] = scanLine(p)
	}
	fmt.Fprintf(&b, "running scans: %d%s\n", len(scans), listSuffix(scans))
	if timeout, _ := e.cfg.IdleTimeout(); timeout > 0 {
		fmt.Fprintf(&b, "idle auto-stop: after %s unused (resumes on next use)\n", timeout)
	}
	rs, _ := remote.Load(e.cfg)
	if len(rs) == 0 {
		b.WriteString("remotes: none.\n")
	} else {
		reach := probeRemotes(ctx, rs)
		b.WriteString("remotes (query with the `server` argument of the SonarQube tools):\n")
		for i, r := range rs {
			br := r.Branch
			if br == "" {
				br = "main branch"
			}
			fmt.Fprintf(&b, "  %s: %s, %s, default branch %s\n", r.Name, r.URL, reach[i], br)
		}
	}
	b.WriteString(secretsNote + "\n")
	return b.String()
}

// listCap is how many sessions, bridges or scans the agent status names;
// the rest are counted, so the tool result stays small on a busy machine.
const listCap = 5

func capList(items []string) []string {
	if len(items) <= listCap {
		return items
	}
	return append(slices.Clone(items[:listCap]), fmt.Sprintf("+%d more", len(items)-listCap))
}

func listSuffix(items []string) string {
	if len(items) == 0 {
		return ""
	}
	return " (" + strings.Join(capList(items), "; ") + ")"
}

func orDash(s string) string {
	if s == "" {
		return "-"
	}
	return s
}

// probeRemotes checks all remotes in parallel with a short timeout.
func probeRemotes(ctx context.Context, rs []remote.Remote) []string {
	out := make([]string, len(rs))
	var wg sync.WaitGroup
	for i, r := range rs {
		wg.Add(1)
		go func() {
			defer wg.Done()
			pctx, cancel := context.WithTimeout(ctx, 3*time.Second)
			defer cancel()
			_, err := sonar.NewToken(r.URL, "").Status(pctx)
			var apiErr *sonar.APIError
			out[i] = "reachable"
			if err != nil && !errors.As(err, &apiErr) {
				out[i] = "UNREACHABLE right now (VPN/network down?)"
			}
		}()
	}
	wg.Wait()
	return out
}

func projectText(ctx context.Context, e *env) string {
	p := e.project
	var b strings.Builder
	fmt.Fprintf(&b, "workspace root: %s\nproject key: %s (from %s)\nproject name: %s\nscanner: %s\n", p.Root, p.Key, p.KeySource, p.Name, p.Build)
	has := func(base, token, key string) string {
		pctx, cancel := context.WithTimeout(ctx, 5*time.Second)
		defer cancel()
		err := sonar.NewToken(base, token).Do(pctx, http.MethodGet, "/api/components/show", url.Values{"component": {key}}, nil)
		var apiErr *sonar.APIError
		switch {
		case err == nil:
			return "has it"
		case errors.As(err, &apiErr):
			return "doesn't have it (scan it / not analyzed there)"
		}
		return "unknown (server not running or unreachable)"
	}
	fmt.Fprintf(&b, "local server: %s\n", has(e.cfg.ServerURL(), e.server.ReadToken(), p.Key))
	rs, _ := remote.Load(e.cfg)
	for _, r := range rs {
		tok, _ := remote.Token(e.cfg, r.Name)
		if k := r.ProjectKey(p.Key); k != p.Key {
			fmt.Fprintf(&b, "remote %s: %s (as %q, saved with remote sync --key)\n", r.Name, has(r.URL, tok, k), k)
			continue
		}
		fmt.Fprintf(&b, "remote %s: %s\n", r.Name, has(r.URL, tok, p.Key))
	}
	return b.String()
}

func scanText(ctx context.Context, e *env, args map[string]any) (string, bool) {
	opt := scan.Options{Tests: e.cfg.Bool(config.ScanTests), Scanner: e.cfg.Get(config.Scanner)}
	if v, ok := args["scanner"].(string); ok && v != "" {
		opt.Scanner = v
	}
	if v, ok := args["tests"].(bool); ok {
		opt.Tests = v
	}
	var log bytes.Buffer
	opt.Out = &log
	idle.Touch(e.cfg)
	err := scan.Run(ctx, e.cfg, e.server, e.project, opt)
	if err != nil {
		return fmt.Sprintf("Scan of %s failed: %v\n\nLast output:\n%s", e.project.Key, err, tail(log.String(), 40)), true
	}
	summary, status := gateSummary(ctx, e)
	if nc := scanNewCodeLine(ctx, e.server.Admin(), e.project.Key); nc != "" {
		summary += "\n" + nc
	}
	if status == scan.GateFailed {
		if us := unsyncedRemotes(e.cfg, e.project.Key, time.Now()); len(us) > 0 {
			summary += fmt.Sprintf("\nCI may judge this project with another gate or rule sets: sonarless_remote_sync "+
				"with remote %q copies them (%s); offer it to the user, then scan again.%s", us[0].name, us[0].why, alsoUnsynced(us))
		}
	}
	return fmt.Sprintf("Scanned %s.\n%s\nThe SonarQube tools (server \"local\") now reflect this scan.",
		e.project.Key, summary), false
}

// gateSummary describes the project's quality gate and returns its status
// ("" when unreadable).
func gateSummary(ctx context.Context, e *env) (string, string) {
	var r struct {
		ProjectStatus struct {
			Status     string
			Conditions []struct {
				MetricKey, Status, ActualValue, ErrorThreshold, Comparator string
			}
		}
	}
	if err := e.server.Admin().Do(ctx, http.MethodGet, "/api/qualitygates/project_status", url.Values{"projectKey": {e.project.Key}}, &r); err != nil {
		return "Quality gate: unknown (" + err.Error() + ")", ""
	}
	var b strings.Builder
	fmt.Fprintf(&b, "Quality gate: %s", r.ProjectStatus.Status)
	for _, c := range r.ProjectStatus.Conditions {
		if c.Status == "ERROR" {
			fmt.Fprintf(&b, "\n  failing: %s = %s (threshold %s %s)", c.MetricKey, c.ActualValue, c.Comparator, c.ErrorThreshold)
		}
	}
	return b.String(), r.ProjectStatus.Status
}

func syncText(ctx context.Context, e *env, args map[string]any) (string, bool) {
	name, _ := args["remote"].(string)
	r, exists, err := remote.Get(e.cfg, name)
	if err != nil || !exists {
		return fmt.Sprintf("No remote named %q. %s", name, secretsNote), true
	}
	token, err := remote.Token(e.cfg, name)
	if err != nil {
		return err.Error(), true
	}
	key, _ := args["key"].(string)
	rc := sonar.NewToken(r.URL, token)
	remoteKey, note, err := remoteProject(ctx, e.cfg, r, rc, e.project, key, "pass the right one as key (it is saved for this project)")
	var u unconfirmedKey
	if errors.As(err, &u) {
		return fmt.Sprintf("%s, or call sonarless_remote_sync with key %q once the user confirms it. Nothing was applied.", err, u.key), true
	}
	if err != nil {
		return err.Error(), true
	}
	if err := e.server.Ensure(ctx); err != nil {
		return "Local SonarQube didn't start: " + err.Error(), true
	}
	rep, err := sonar.SyncProject(ctx, rc, e.server.Admin(), remoteKey, e.project.Key, e.project.Name, r.Name)
	if rep == nil {
		return fmt.Sprintf("Sync from %s failed: %v", name, err), true
	}
	markSynced(e, r.Name, rep, err)
	var b strings.Builder
	if note != "" {
		b.WriteString(note + "\n")
	}
	fmt.Fprintf(&b, "Synced %s from %s (%s).\nquality gate: %s\n", e.project.Key, name, r.URL, rep.Gate)
	for _, s := range rep.GateSkipped {
		fmt.Fprintf(&b, "  skipped condition: %s\n", s)
	}
	if len(rep.Profiles) > 0 {
		fmt.Fprintf(&b, "rule sets: %s\n", strings.Join(rep.Profiles, ", "))
	}
	if len(rep.ProfilesSame) > 0 {
		fmt.Fprintf(&b, "rule sets already identical for %d languages\n", len(rep.ProfilesSame))
	}
	for _, f := range rep.RuleFailures {
		fmt.Fprintf(&b, "  %s\n", f)
	}
	if rep.NewCode != "" {
		fmt.Fprintf(&b, "new code: %s\n", rep.NewCode)
	}
	for _, sk := range rep.ProfilesSkip {
		fmt.Fprintf(&b, "  rule set not copied: %s\n", sk)
	}
	if err != nil {
		fmt.Fprintf(&b, "Partly applied; problems: %v\n", err)
		return b.String(), true
	}
	b.WriteString("Run sonarless_scan to see the project through these rules.")
	return b.String(), false
}

func tail(s string, n int) string {
	lines := strings.Split(strings.TrimRight(s, "\n"), "\n")
	if len(lines) > n {
		lines = lines[len(lines)-n:]
	}
	return strings.Join(lines, "\n")
}
