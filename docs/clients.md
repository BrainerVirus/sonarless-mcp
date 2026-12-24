# AI clients

sonarless-mcp registers one `sonarqube` MCP server in Claude Code, Grok Build
(formerly Cursor: its desktop app and its `grok` terminal UI), opencode, VS
Code and Codex. Every client shares one SonarQube server on the machine,
and sonarless-mcp answers the SonarQube MCP tools itself (the
[native engine](configuration.md#mcp-engine)); with
`SONARLESS_MCP_ENGINE=java` they share one SonarQube MCP container instead.

## Setup

```sh
sonarless-mcp setup                          # picker: installed clients preselected
sonarless-mcp setup --list                   # what is detected/configured; change nothing
sonarless-mcp setup --yes                    # every detected client, no picker
sonarless-mcp setup --clients claude,cursor  # these clients, no picker
sonarless-mcp setup --stdio --yes            # the stdio bridge everywhere instead of direct HTTP
sonarless-mcp setup --remove --yes           # unregister from every configured client
```

Client ids: `claude`, `cursor` (Grok Build; `grok` works too), `opencode`,
`vscode`, `codex`. Without a terminal, setup needs `--yes`, `--clients` or
`--list`.

Setup edits only the `sonarqube` entry of each client's config: Claude Code
through `claude mcp add-json` (user scope), Grok Build `~/.cursor/mcp.json`
(read by both its app and its terminal UI),
opencode `opencode.json`, VS Code's Copilot `~/.copilot/mcp-config.json`
(`$COPILOT_HOME`), Codex `config.toml`. If a
client already has a different `sonarqube` server (say, your company's remote
SonarQube), it is left untouched and sonarless-mcp registers as
`sonarqube-local` instead. To register by hand, print the snippets for a
client:

```sh
sonarless-mcp mcp-config claude   # or opencode, cursor, vscode, codex
```

Restart the clients after setup. The first tool call pulls the SonarQube
images (a few GB); `sonarless-mcp start` gets that out of the way.

## How clients connect

```text
Claude Code ─┐  direct HTTP        ┌───────────────────────┐  Web API   ┌──────────────┐
Cursor ──────┼────────────────────▶│ sonarless-mcp gateway ├───────────▶│ SonarQube    │
opencode ────┤                     │ (one per machine,     │            │ (one server) │
Codex ───────┤                     │  127.0.0.1:9233)      │            └──────────────┘
VS Code ─────┘                     └───────────────────────┘                   ▲
(--stdio or unmet needs: sonarless-mcp mcp, one per session) ──────────────────┘
```

The gateway and the bridge answer the SonarQube tools from SonarQube's Web
API. With `SONARLESS_MCP_ENGINE=java` they relay each call to the shared
sonarqube-mcp container (`127.0.0.1:9235`, `SONARLESS_MCP_PORT`) instead,
which queries SonarQube.

- **The gateway** (`sonarless-mcp serve`) is one Streamable HTTP endpoint,
  `http://127.0.0.1:9233/sonarless-mcp` (`SONARLESS_GATEWAY_PORT`), for every
  client, so no per-client process runs. The client sends its directory in an
  `X-Sonarless-Workspace` header, and the gateway keeps one session per
  workspace (forgotten after an hour unused). A client that can't put its
  workspace in a header (opencode, VS Code's Copilot harness, Grok Build's
  terminal UI), or that names your home folder because one process serves all
  its projects, is asked instead to pass it as a `workspace` argument on each
  tool call (the absolute path of the project), which the gateway routes on and
  strips before the call reaches SonarQube: MCP replaces roots with exactly
  this. Every tool works that way, `sonarless_scan` included.
- **The stdio bridge** (`sonarless-mcp mcp [workspace]`) does the same for one
  client session over stdin/stdout. Setup uses it for a client whose
  requirements for the gateway (below) are not met, and everywhere with
  `--stdio`.
- Both start (or resume) the SonarQube container (with `java`, the MCP
  container too) on the first request, so nothing needs
  to run when a client connects. If Docker itself is down, the agent sees
  `sonarless_status` and a "not available" note instead of the SonarQube tools.
- Tokens are kept valid (regenerated under a lock, so clients never revoke each
  other's), and `initialize` / `tools/list` are answered from cache during a
  cold start so clients don't time out. A client connecting for the very first
  time while SonarQube still starts sees only the `sonarless_*` tools and is
  told (`notifications/tools/list_changed`) when the rest appear.
- Tools that take a `projectKey` default to the workspace's project (when that
  project exists on the server), and the agent is told which project it is.
- Claude Code loads `sonarless_scan`, `search_sonar_issues_in_projects` and, when
  remotes exist, `sonarless_remote_sync` at the start of a session, and finds the
  other tools when it needs them. That costs roughly 1,000 tokens per session;
  `"alwaysLoad": false` in the server's Claude Code entry turns it off, and
  `setup` keeps that setting.

### Gateway token and autostart

The gateway answers only requests that carry the token in
`<config dir>/mcp-gateway-token` (created by setup, readable only by you) and
refuses requests from web pages (`Origin` / `Host` checks). Client configs
reference the token instead of holding it:

| Client | Entry | Token from | Workspace from | Gateway started by |
|---|---|---|---|---|
| Claude Code | `type: http` | `headersHelper`: `sonarless-mcp ensure --headers` | the helper: Claude Code's working directory | that same helper, before each connection |
| opencode | `type: remote`, `oauth: false` (2.x under `mcp.servers`, 1.x under `mcp`) | `{file:<token file>}` | the `workspace` tool argument (one opencode process serves every project) | login autostart |
| Grok Build (Cursor) | `url` + `headers` | `${env:SONARLESS_MCP_TOKEN}` | `${workspaceFolder}` | login autostart |
| VS Code | `type: http` in `~/.copilot/mcp-config.json` | `${SONARLESS_MCP_TOKEN}` | the `workspace` tool argument | login autostart |
| Codex | `url` + `bearer_token_env_var` | `SONARLESS_MCP_TOKEN` | `env_http_headers` → `PWD` | login autostart |

Grok Build, VS Code and Codex can only read the token from the environment. Add the
line setup prints to your shell profile, open a new terminal and re-run setup:

```sh
export SONARLESS_MCP_TOKEN="$(cat ~/.config/sonarless-mcp/mcp-gateway-token)"   # Linux path; setup prints yours
```

Until a client's requirement is met (or if the autostart cannot be installed),
setup registers the stdio bridge for it and says why.

VS Code 1.150 runs agents on the Copilot harness, which reads
`~/.copilot/mcp-config.json` natively; the editor's own user `mcp.json` is the
deprecated Local harness's format. Setup writes the Copilot file and removes
the `sonarqube` entry an older sonarless-mcp left in the editor's `mcp.json`,
so the server isn't listed twice; your other servers there stay.

The login autostart is a systemd user unit
(`~/.config/systemd/user/sonarless-mcp-gateway.service`) on Linux, a
LaunchAgent (`~/Library/LaunchAgents/io.github.brainervirus.sonarless-mcp.gateway.plist`)
on macOS, and on Windows a per-user Run key (no admin) that starts
`%AppData%\sonarless-mcp\gateway-autostart.vbs` through `wscript`, so no
console window shows. Setup installs it when a chosen client needs it. Its log
is `<cache dir>/gateway.log`.

`sonarless-mcp setup --remove`, once no client uses the gateway any more,
removes the autostart and stops a running gateway (it records its pid in
`<cache dir>/gateway.pid` and stops that pid only if it still runs
`sonarless-mcp serve`). `sonarless-mcp stop --all` stops the gateway too (see
[Scanning and the server](scanning.md#stop-and-reset)).

## What agents get

Besides SonarQube's own tools, the `sonarqube` server offers sonarless-mcp's
features as tools, so any client can use them without knowing the CLI:

| Tool | Does |
|---|---|
| `sonarless_status` | containers and their memory, gateway sessions, running bridges and scans, remotes and whether they're reachable |
| `sonarless_doctor` | the `sonarless-mcp doctor` checks as JSON, each with its fix command (read-only: it repairs nothing) |
| `sonarless_feedback_draft` | a scrubbed GitHub issue draft with the doctor report, and the `sonarless-mcp feedback` command you run to send it (it never posts) |
| `sonarless_project` | detected project key and name, their source, which servers have the project |
| `sonarless_scan` | scan the workspace locally and report the quality gate and where new code starts |
| `sonarless_new_code` | the new code definition on a server (local or a remote), the date new-code measures count from and the latest analyses with their versions; warns when no scan sets `sonar.projectVersion`, so new code never moves |
| `sonarless_remote_sync` | align local rules with a remote (CI); only when remotes exist |

Anything that needs a token (adding a remote, changing its token) stays a
terminal command: the tools tell the agent the exact command to give you, and a
token never passes through the chat. `SONARLESS_MCP_AGENT_TOOLS=false` hides
these tools.

Every SonarQube tool also takes an optional `server` argument: `local`
(default) or the name of a [remote](remotes.md).

### Argument fixes

The SonarQube tools reject any argument their schema doesn't declare, or of the
wrong JSON type, with a validator error agents tend to misread. With either
[engine](configuration.md#mcp-engine), sonarless-mcp checks each call against
the tool's schema first. A call the schema accepts is sent unchanged;
otherwise:

- An older or Web API name is read as the tool's own: `projects`,
  `projectKey` and `componentKeys` as `projectKeys` on the issue search,
  `sinceLeakPeriod` as `inNewCodePeriod` (and the reverse on
  `search_security_hotspots`), `ps` / `p` as `pageSize` / `pageIndex`,
  `metrics` as `metricKeys`, `rule` as `show_rule`'s `key`. The result says what
  was read as what.
- An array sent as a string, JSON (`"[\"a\",\"b\"]"`) or comma-separated
  (`"a,b"`), becomes the array; booleans and numbers sent as strings become
  booleans and numbers; enum values in the wrong case (`high`) are fixed.
- A new-code filter on a tool without one is dropped, with a note.
- Any other unknown argument fails the call with the tool's real argument
  names, before it reaches SonarQube.

SonarQube's issue search can't mix a project, source files and test files in
one query (it answers 400, "All components must have the same qualifier").
When `search_sonar_issues_in_projects` gets `files` together with the project
they belong to, the project is dropped (the files already scope the search);
when the files are of both kinds, each is searched on its own and the results
are merged into the page asked for, in the order given (at most 50 files per
call).

## Agent skill

`sonarless-mcp setup` also installs a `sonarless-mcp` skill, a short guide
the agent loads when you ask about SonarQube or sonarless, into two
directories: `~/.claude/skills` for Claude Code, and the shared
`~/.agents/skills` that Codex, Grok Build (app and terminal UI), opencode and
VS Code read. Since those clients read both, one copy each keeps any of them
from loading the skill twice. A copy an older sonarless-mcp put in a client's
own directory (`~/.codex/skills`, which Codex no longer reads,
`~/.cursor/skills`, `~/.config/opencode/skills`) is removed when setup or
`skill install` runs, and kept up to date until then. Setup never overwrites
a skill of yours with the same name, and `setup --remove` keeps the shared
copy while another configured client still reads it.

```sh
sonarless-mcp skill list            # each copy: dir, version, state, auto|manual
sonarless-mcp skill list --json
sonarless-mcp skill sync            # rewrite the copies in your home dir at this version now
sonarless-mcp skill sync --force    # also downgrade copies a newer sonarless-mcp wrote
sonarless-mcp skill install                      # into every detected client
sonarless-mcp skill install --dir .claude/skills # e.g. into a repository
sonarless-mcp skill uninstall --dir .claude/skills
sonarless-mcp skill print           # the SKILL.md this binary carries
```

Each copy is stamped with the version that wrote it. A copy is `current` (this
version), `stale` (older, or written before copies were stamped), `newer` (a
newer sonarless-mcp wrote it; this one leaves it alone) or `missing` (deleted,
or replaced by a skill sonarless-mcp did not write; `skill sync` forgets it and
never re-creates it).

Copies in your home directory update themselves (`auto`): `upgrade` has the
new binary sync them and prints one line per copy, and the first command a
newer release runs catches any it missed. A copy inside a git repository is
`manual`: it changes only when you run `skill install --dir` there again. The
list of copies is `skills.json` in the config dir. Every run also adopts our
copies it finds in a home skills directory (`~/.agents/skills` and each
client's) that the list lacks: ones earlier versions or other tools installed.
A copy you delete is forgotten, never re-created. `skill sync` exits 1 when a
copy could not be rewritten.
