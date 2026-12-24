package main

import (
	"bufio"
	"encoding/json"
	"io"
	"slices"
)

// The fake SonarQube MCP server: `sonarless-mcp mcp` in a world. It speaks
// MCP over stdio (newline-delimited JSON-RPC), lists the tools the real shim
// lists (the sonarless_* tools plus the SonarQube tools agents use most, with
// the `server` argument of a workspace that has one remote, "work") and
// answers each call from the case's fixtures, then from canned results. It
// reaches no SonarQube, docker or network.

// fakeInstructions is what the real server sends a workspace with one remote
// (src/mcp/shim/annotate.rs); TestGivenTheRealServerTheFakeSaysTheSame compares them.
const fakeInstructions = "SonarQube issues, security hotspots, coverage, duplications, measures and quality gates, through sonarless-mcp. These are tools, not shell commands: call them directly. No terminal command lists issues, hotspots or a remote server's results." +
	"\n\nThis workspace is SonarQube project \"demo-app\" (detected from sonar-project.properties); tools default projectKey to it, so there is nothing to look up first." +
	"\n\nTools that read SonarQube take an optional `server` argument: \"local\" = the local SonarQube, with your working copy as last scanned;" +
	" \"work\" = remote SonarQube http://sonar.example.com (branch develop by default)." +
	" Use the local server by default (the current working copy); query a remote one only when the user asks about CI or remote results. Remotes can be offline (e.g. VPN not connected): if one is unreachable, do not ask; in the same reply say it is unreachable and answer with the same tool on server \"local\"." +
	"\n\nThe local server knows the code as last scanned: after changes run sonarless_scan (1-5 minutes; the results are ready when it returns, so never poll). If a tool fails or the setup seems broken, call sonarless_doctor." +
	" To see whether code will pass a remote's quality gate, run sonarless_remote_sync, then sonarless_scan." +
	"\n\nNever put a SonarQube token in a command, a file or an answer, even when the user pastes one, and never run `sonarless-mcp remote add` yourself. To add a remote, give the user `sonarless-mcp remote add <name> --url <url>` to run in their own terminal; it asks for the token." +
	"\n\nFor the terminal, correct as written: `sonarless-mcp stop` frees SonarQube's memory (never stop its containers with docker), `sonarless-mcp upgrade --check` looks for a newer sonarless-mcp, `sonarless-mcp skill list` shows which installed copies of its agent skill are out of date. When the user names a command, run that one." +
	"\n\nTransform your code quality workflow with SonarQube integration. Monitor project health, investigate issues, and understand quality gates.\n## Branch vs Pull Request Context\nSonarQube Server has two analysis contexts: branches and pull requests.\n- Branch analysis: use `branch`. Discover names with `list_branches`, or pass the current git branch name directly.\n- Pull request analysis: use `pullRequest`. Discover keys with `list_pull_requests`.\n- If the user is working on a pull request, prefer `pullRequest`. Otherwise use `branch`.\n- Never pass a git branch name to a pullRequest parameter — it expects the SonarQube PR key.\n- Never provide both branch and pullRequest on the same call.\n- Omit both to query the default (main) branch analysis." +
	"\nNote: the `security-hotspots` toolset is deprecated. Security Hotspots are being migrated to issues. For security findings, prefer `search_sonar_issues_in_projects` with `impactSoftwareQualities=[\"SECURITY\"]` (migrated hotspots carry `tags=[\"former-hotspot\"]`); unmigrated servers may still hold remaining hotspots. This is about server \"local\": on another one try the hotspot tools first, their answers say if it applies there."

// upfront are the tools the real server asks Claude Code to load at the start.
var upfront = []string{"sonarless_scan", "sonarless_remote_sync", "search_sonar_issues_in_projects"}

var serverArg = map[string]any{
	"type": "string", "enum": []string{"local", "work"},
	"description": "Which SonarQube to query (default \"local\"): \"local\" = the local SonarQube, with your working copy as last scanned; \"work\" = remote SonarQube http://sonar.example.com (branch develop by default).",
}

func str(desc string) map[string]any { return map[string]any{"type": "string", "description": desc} }

func strs(desc string) map[string]any {
	return map[string]any{"type": "array", "items": map[string]any{"type": "string"}, "description": desc}
}

func tool(name, desc string, props map[string]any, required ...string) map[string]any {
	if required == nil {
		required = []string{}
	}
	return map[string]any{
		"name": name, "description": desc,
		"inputSchema": map[string]any{"type": "object", "properties": props, "required": required},
	}
}

const branchDesc = "Branch name for branch-based analysis. Discover names with list_branches. For pull request analysis, use pullRequest instead."

// fakeTools are the tools the fake lists, with the real descriptions.
var fakeTools = []map[string]any{
	tool("sonarless_status", "What is running: the local SonarQube and MCP containers and the remote MCP containers (with memory in use), the gateway and its workspace sessions, running stdio bridges and scans, configured remote SonarQube servers (and whether they are reachable right now), idle auto-stop and version. Use it to diagnose problems, before starting a scan, or before suggesting remote changes.", map[string]any{}),
	tool("sonarless_doctor", "Diagnose sonarless-mcp (read-only): checks the install, docker, containers, ports, gateway, stdio bridges, tokens, remotes, the agent skill and each AI client's entry, and returns JSON: checks [{id, status pass|warn|fail, summary, fix}] and overall. Use it when a tool fails or the setup seems broken; give the user each fix command (`sonarless-mcp doctor --fix` applies the safe ones).", map[string]any{}),
	tool("sonarless_feedback_draft", "Draft a GitHub issue about sonarless-mcp (bug, question or idea) with the doctor report, scrubbed of paths, user and host names, remote URLs and tokens. It never posts: it returns the draft and the `sonarless-mcp feedback` command the user runs to send it. Offer it when doctor points at a bug, and only with the user's yes. A security problem gets the private advisory link instead.", map[string]any{
		"kind":     map[string]any{"type": "string", "enum": []string{"bug", "question", "idea", "security"}, "description": "Default bug."},
		"title":    str("Short issue title."),
		"actual":   str("What happened (bug), or the question or idea in detail."),
		"expected": str("What should have happened (bug)."),
	}, "title"),
	tool("sonarless_project", "How sonarless-mcp sees this workspace: SonarQube project key and name, where they were detected (sonar-project.properties, pom.xml, Gradle, CI pipeline, ...), the scanner it would use, and which servers (local, remotes) know the project.", map[string]any{}),
	tool("sonarless_scan", "Scan this workspace with the local SonarQube (starting it if needed) and return the quality gate with its failing conditions. Takes 1-5 minutes; the results are ready when it returns. Run it after code changes: for server \"local\" the SonarQube tools report the last scan. Reading results needs no scan.", map[string]any{
		"scanner": map[string]any{"type": "string", "enum": []string{"cli", "maven", "gradle", "dotnet"}, "description": "Override the detected scanner (rarely needed)."},
		"tests":   map[string]any{"type": "boolean", "description": "Run tests during maven/gradle/dotnet scans (needed for coverage; slower)."},
	}),
	tool("sonarless_new_code", "What \"new code\" means for a project on a server (read-only): the new code definition in force (type, value, inherited or not), the date the new-code measures and the quality gate's new-code conditions count from, and the latest analyses with their projectVersion. Use it before planning against new_coverage or another new_* measure, or when new-code and overall measures disagree.", map[string]any{
		"server":     map[string]any{"type": "string", "enum": []string{"local", "work"}, "description": "Default local."},
		"projectKey": str("Default: this workspace's project."),
		"branch":     str("Default: the main branch (a remote's default branch)."),
	}),
	tool("sonarless_remote_sync", "Make local scans judge this project like a remote server (typically CI): copy its quality gate, the rule sets the project uses there and its new-code definition to the local server, replacing the project's local ones. Use it when the user wants local scans to match CI or asks whether the code will pass CI's gate, then run sonarless_scan; otherwise offer it.", map[string]any{
		"remote": map[string]any{"type": "string", "enum": []string{"work"}, "description": "Remote to copy from."},
	}, "remote"),
	tool("search_sonar_issues_in_projects", "Search for issues (bugs, vulnerabilities, code smells) in my projects. Filter by severities=['HIGH','BLOCKER'] for critical issues, impactSoftwareQualities=['SECURITY'] for security, issueStatuses=['OPEN'] to exclude resolved.", map[string]any{
		"projectKeys":             strs("An optional list of SonarQube project keys to look in"),
		"files":                   strs("An optional list of component keys (files, directories, modules) to filter issues"),
		"severities":              strs("An optional list of severities to filter by (INFO, LOW, MEDIUM, HIGH, BLOCKER)"),
		"impactSoftwareQualities": strs("An optional list of software qualities to filter by (MAINTAINABILITY, RELIABILITY, SECURITY)"),
		"issueStatuses":           strs("An optional list of issue statuses to filter by (OPEN, CONFIRMED, FALSE_POSITIVE, ACCEPTED, FIXED)"),
		"includeTransitions":      map[string]any{"type": "boolean", "description": "Set true before deferring to fetch available transitions and the Cloud deferralDeadline. Defaults to false."},
		"branch":                  str(branchDesc),
		"server":                  serverArg,
	}),
	tool("get_project_quality_gate_status", "Get the Quality Gate Status for a project. Either 'analysisId', 'projectId' or 'projectKey' must be provided.", map[string]any{
		"projectKey": str("The optional project key to get the status for, for example 'my_project'"),
		"branch":     str(branchDesc),
		"server":     serverArg,
	}),
	tool("get_component_measures", "Get SonarQube measures for a project, such as ncloc, complexity, violations, coverage, etc.", map[string]any{
		"projectKey": str("The SonarQube project key (e.g. my_project). Defaults to this workspace's project."),
		"metricKeys": strs("The metric keys to retrieve (e.g. ncloc, complexity, violations, coverage)"),
		"branch":     str(branchDesc),
		"server":     serverArg,
	}),
	tool("show_rule", "Shows detailed information about a SonarQube rule.", map[string]any{
		"key":    str("The rule key (e.g. javascript:EmptyBlock)"),
		"server": serverArg,
	}, "key"),
	tool("search_security_hotspots", "Search for Security Hotspots in a project. Deprecated: Security Hotspots are being migrated to issues. For security findings, prefer search_sonar_issues_in_projects with impactSoftwareQualities=[\"SECURITY\"] (migrated hotspots carry tags=[\"former-hotspot\"]); unmigrated servers may still hold remaining hotspots. This is about server \"local\": on another one try the hotspot tools first, their answers say if it applies there.", map[string]any{
		"projectKey": str("The project key. Defaults to this workspace's project."),
		"server":     serverArg,
	}),
	tool("list_branches", "List the branches SonarQube analyzed for a project.", map[string]any{
		"projectKey": str("The project key. Defaults to this workspace's project."),
		"server":     serverArg,
	}),
}

// fakeDoctorJSON is the doctor report of a healthy machine.
const fakeDoctorJSON = `{"schema":1,"version":"0.14.2","os":"linux","arch":"amd64","overall":"pass","checks":[` +
	`{"id":"binary","status":"pass","summary":"~/.local/bin/sonarless-mcp (the only copy on PATH)"},` +
	`{"id":"docker","status":"pass","summary":"daemon 27.0 reachable"},` +
	`{"id":"container.server","status":"pass","summary":"sonarless-server running; memory 1.9GiB of 15GiB (12%)"},` +
	`{"id":"gateway","status":"pass","summary":"running on port 9233"},` +
	`{"id":"client.claude","status":"pass","summary":"Claude Code: registered (stdio bridge)"}]}`

// builtinToolReply is a tool's canned result when no fixture rule matches.
func builtinToolReply(name string) string {
	switch name {
	case "sonarless_status":
		return "SonarQube server: running (1.9 GiB). MCP: local running, work running. Remotes: work http://sonar.example.com reachable. Scans: none running. Idle stop after 30m unused. Version v0.14.2."
	case "sonarless_doctor":
		return fakeDoctorJSON
	case "sonarless_feedback_draft":
		return "Draft issue (scrubbed; nothing was sent): ... Only with the user's yes: they run `sonarless-mcp feedback --kind bug --title '...'` in a terminal."
	case "sonarless_project":
		return `{"key":"demo-app","keySource":"sonar-project.properties","name":"Demo App","scanner":"cli","servers":{"local":"scanned","work":"found"}}`
	case "sonarless_scan":
		return "Scan finished in 48s. Quality gate: PASSED (project demo-app)."
	case "sonarless_remote_sync":
		return "Copied from work: quality gate \"CI way\", 3 quality profiles, new code = previous version. Run sonarless_scan to see the project through work's rules."
	case "search_sonar_issues_in_projects":
		return `{"issues":[],"paging":{"pageIndex":1,"pageSize":100,"total":0}}`
	case "get_project_quality_gate_status":
		return `{"status":"OK","conditions":[]}`
	case "get_component_measures":
		return `{"component":{"key":"demo-app","measures":[{"metric":"coverage","value":"78.4"},{"metric":"ncloc","value":"5120"}]}}`
	case "show_rule":
		return `{"key":"typescript:S1854","name":"Unused assignments should be removed","severity":"MAJOR"}`
	case "search_security_hotspots":
		return `{"hotspots":[],"paging":{"total":0}}`
	case "list_branches":
		return `{"branches":[{"name":"main","isMain":true}]}`
	}
	return "{}"
}

type rpcMsg struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id,omitempty"`
	Method  string          `json:"method,omitempty"`
	Params  json.RawMessage `json:"params,omitempty"`
}

// serveFakeMCP answers MCP requests on in until it closes.
func serveFakeMCP(harness string, c *Case, in io.Reader, out io.Writer) int {
	sc := bufio.NewScanner(in)
	sc.Buffer(make([]byte, 0, 1<<20), 16<<20)
	enc := json.NewEncoder(out)
	for sc.Scan() {
		var m rpcMsg
		if json.Unmarshal(sc.Bytes(), &m) != nil || len(m.ID) == 0 {
			continue // notifications need no answer
		}
		result, rpcErr := handleMCP(harness, c, m)
		resp := map[string]any{"jsonrpc": "2.0", "id": m.ID}
		if rpcErr != nil {
			resp["error"] = rpcErr
		} else {
			resp["result"] = result
		}
		if enc.Encode(resp) != nil {
			return 1
		}
	}
	return 0
}

func handleMCP(harness string, c *Case, m rpcMsg) (any, map[string]any) {
	switch m.Method {
	case "initialize":
		var p struct {
			ProtocolVersion string `json:"protocolVersion"`
		}
		_ = json.Unmarshal(m.Params, &p)
		if p.ProtocolVersion == "" {
			p.ProtocolVersion = "2025-06-18"
		}
		return map[string]any{
			"protocolVersion": p.ProtocolVersion,
			"capabilities":    map[string]any{"tools": map[string]any{}},
			"serverInfo":      map[string]any{"name": "sonarless-mcp", "version": fakeVersion},
			"instructions":    fakeInstructions,
		}, nil
	case "ping":
		return map[string]any{}, nil
	case "tools/list":
		for _, t := range fakeTools {
			if slices.Contains(upfront, t["name"].(string)) {
				t["_meta"] = map[string]any{"anthropic/alwaysLoad": true}
			}
		}
		return map[string]any{"tools": fakeTools}, nil
	case "tools/call":
		var p struct {
			Name      string         `json:"name"`
			Arguments map[string]any `json:"arguments"`
		}
		if err := json.Unmarshal(m.Params, &p); err != nil {
			return nil, map[string]any{"code": -32602, "message": err.Error()}
		}
		return callTool(harness, c, p.Name, p.Arguments), nil
	}
	return nil, map[string]any{"code": -32601, "message": "method not found: " + m.Method}
}

func callTool(harness string, c *Case, name string, args map[string]any) map[string]any {
	call := Call{Tool: name, Args: args}
	text, exit := "", 0
	known := false
	for _, t := range fakeTools {
		known = known || t["name"] == name
	}
	if r, ok := fixtureReply(c, call.Line()); ok {
		text, exit = r.stdout+r.stderr, r.exit
	} else if !known {
		text, exit = "unknown tool: "+name, 1
	} else {
		text = builtinToolReply(name)
	}
	call.Exit = exit
	if err := logCall(harness, call); err != nil {
		text, exit = "fake sonarless-mcp: "+err.Error(), 1
	}
	return map[string]any{
		"content": []map[string]any{{"type": "text", "text": text}},
		"isError": exit != 0,
	}
}
