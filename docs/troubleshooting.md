# Troubleshooting

Start with:

```sh
sonarless-mcp doctor      # every check, pass/warn/fail, with the command that fixes each
sonarless-mcp status      # what runs, how much memory it takes, when it stops itself
sonarless-mcp project     # which project key this directory resolves to
sonarless-mcp config      # effective settings and where each came from
sonarless-mcp setup --list
sonarless-mcp version
```

Exit status is 0 on success and 1 on any error. A usage error names the flag
you were probably after: `scan --tets` answers "did you mean --tests?", and
`scan --tests=12` says that `--tests` takes no value. `sonarless-mcp <command> --help`
lists the rest.

## Doctor

`sonarless-mcp doctor` runs every check at once, with short timeouts, and
prints each as `PASS`, `WARN` or `FAIL` with the exact command that fixes it:

| Check | Looks at |
|---|---|
| `binary` | which sonarless-mcp runs, and other copies on PATH |
| `version` | this version against the cached latest release (`--check-latest` asks GitHub) |
| `auto-upgrade` | the last background upgrade, its failure and `<cache dir>/update.log` |
| `docker` | the docker CLI, the daemon and permission to use it |
| `container.server`, `container.mcp` | state, image, memory in use against the limit |
| `port.server`, `port.mcp`, `port.gateway` | free, used by sonarless-mcp, or taken by another program |
| `gateway`, `gateway.autostart` | the gateway's version against this binary, and the login service the direct clients need |
| `bridges` | stdio bridges still running an older binary (restart those clients) |
| `token` | the local server accepts the stored token |
| `remote.<name>` | each remote: reachable (offline is a warning) and its token accepted |
| `engine` | java or native, and the MCP class-data archive |
| `skill` | stale or missing agent skill copies |
| `client.<id>` | each detected AI client is registered and runs this binary |
| `project` | the project detected in the current directory |
| `config.project` | only when the project's `.sonarless.env` sets a machine-wide setting such as a port: a warning, since it is ignored there |
| `config.<SETTING>` | only when a port setting is invalid: then it is the only check doctor runs ([configuration](configuration.md)) |

It reaches only localhost and your remotes (and GitHub with `--check-latest`).
`--json` prints
`{schema, version, os, arch, checks: [{id, status, summary, fix}], overall}`;
the `schema` number changes only if a field is removed or changes meaning.
Agents get the same JSON from the read-only `sonarless_doctor` tool.

`sonarless-mcp doctor --fix` lists the safe local repairs it found (register
a client again, install or refresh skill copies, start the gateway or the
server, install the login service, create a new local token), asks y/N and applies them; `--yes` skips
the question, and without a terminal it is required. It never deletes
containers, volumes or data.

Exit status: 0 when every check passes or warns, 1 when any check fails.

## Reporting a problem

`sonarless-mcp feedback` drafts a GitHub issue: the kind (`bug`, `question`
or `idea`), a title, what happened and what you expected (flags, or asked in
a terminal), the version, OS and architecture, and the doctor report.

Before anything is sent the draft is scrubbed:

| Found | Becomes |
|---|---|
| your home directory | `~` |
| the project's directory (also its folder name in other path forms), key and name | `<project>`, `<project-key>` |
| your user name, this machine's host name and its domain, in any case | `<user>`, `<host>` |
| a URL on any host but localhost and github.com, a git remote such as `git@host:org/repo.git` | `<remote-1>`, `<remote-2>`, … |
| a GitHub repository other than sonarless-mcp's | `<repo>` |
| remote names in the doctor report | `<remote-name-1>`, … |
| tokens (local, gateway, remotes, `squ_…`, GitHub, bearer), passwords, long opaque strings | `<token>`, `<secret>` |
| e-mail addresses, IPv4 and IPv6 addresses other than loopback | `<email>`, `<ip>` |

The scrubber only knows what this machine tells it. A host name of another
machine typed without a URL (`build-07 is down`) and a remote's name in what
you write (`it fails against work`) stay as typed: the preview says so, so
check the text above the y/N question before sending.

It then prints the exact title and body and asks y/N. Without a terminal
`--yes` is required; `--dry-run` prints and sends nothing. With the GitHub
CLI installed and logged in it runs `gh issue create`; otherwise it opens the
prefilled issue page in your browser, or, when the body is too long for a
link, saves it to a file in the cache dir and prints the page to paste it on.

```sh
sonarless-mcp feedback --kind bug --title "scan fails on Gradle 9" --actual "exit 1 after compile" --expected "a scan" --dry-run
```

Agents can draft one with the `sonarless_feedback_draft` tool, which never
posts: it returns the draft and the command for you to run.

A security problem is never posted publicly: `--kind security` prints the
link to report it privately ([SECURITY.md](../SECURITY.md)).

## Install and PATH

- **`sonarless-mcp: command not found` right after install.** Run `rehash`
  (zsh) or `hash -r` (bash), or open a new tab (Warp reads PATH only when a tab
  starts). New terminals pick it up from the shell startup files the installer
  edited ([Install](install.md#path)).
- **Docker not found or not running.** sonarless-mcp needs Docker (Docker
  Desktop on macOS and Windows). With Docker down, agents see only
  `sonarless_status` and a "not available" note.

## AI clients

- **A client does not show the `sonarqube` tools.** Restart it after `setup`.
  The first call after a cold start can take a minute while SonarQube starts;
  the tools appear once it answers.
- **Setup kept the stdio bridge for Grok Build (Cursor), VS Code or Codex.** Those clients
  read the gateway token from `SONARLESS_MCP_TOKEN`; export it in your shell
  profile (setup prints the line), open a new terminal and re-run setup
  ([AI clients](clients.md#gateway-token-and-autostart)).
- **Tools ask for a `workspace`.** The client serves several projects over one
  connection, or did not say which project it is in: the agent passes the
  absolute path of the project directory on each call
  ([AI clients](clients.md)). Your home folder is not a project, nor is a
  folder that only contains it, unless it has a `sonar-project.properties` or
  `.sonarless.env`.
- **Gateway problems.** Its log is `<cache dir>/gateway.log`;
  `sonarless-mcp ensure` starts it if it is not running.
- **Your own `sonarqube` server entry.** Setup leaves it alone and registers as
  `sonarqube-local`.

## Server and scans

- **The first call is slow.** SonarQube is starting: it stops itself after
  `SONARLESS_IDLE_TIMEOUT` (default 30m) unused and resumes on demand.
- **A big project's report fails with OutOfMemoryError.** Raise
  `SONARLESS_CE_HEAP` in `config.env` ([Configuration](configuration.md#settings)).
- **The wrong project key.** `sonarless-mcp project` shows where it came from;
  set `SONARLESS_PROJECT_KEY` in the project's `.sonarless.env` to override it.
- **No coverage in build-based scans.** Pass `--tests` or set
  `SONARLESS_SCAN_TESTS=true`.
- **The MCP server starts slower than usual** (`java` engine). `sonarless-mcp appcds` shows its
  class-data archive: `failed` says why (and when it is tried again),
  `sonarless-mcp appcds rebuild` builds it again now
  ([Configuration](configuration.md#mcp-class-data-archive-appcds)).
- **Free the memory now.** `sonarless-mcp stop` (containers) or
  `sonarless-mcp stop --all` (the gateway too).
- **Start over.** `sonarless-mcp reset --yes` wipes the current SonarQube
  version's history.

## Remotes

- **"unreachable".** You are probably off the VPN or network; the local server
  keeps working.
- **Token rejected.** `sonarless-mcp remote update <name> --token`. Use a User
  token (`squ_…`), not an analysis token.
- **"the … MCP bridge dropped the connection".** With the `java` engine, the MCP container in front
  of the server crashed or restarted mid-call. The bridge restarts it and
  sends a read-only call (searches, measures, gate status) once more; a call
  that changes data (an issue or hotspot status) is not sent again, because
  it may already have been applied. If it happens again, `sonarless-mcp status`
  shows the container's state and `sonarless-mcp remote list` whether the
  remote answers.
- **A new remote does not show up.** The next tool call already accepts it; if
  the client still lists the old `server` choices, reconnect the MCP server
  ([Remotes](remotes.md#asking-about-a-remote)).

## Upgrades and the skill

- **`upgrade` refused a release** (signature or checksum check failed). The
  installed binary is unchanged; do not work around it. `--allow-unsigned` is
  only for deliberately going back to a release from before signing (v0.8.1 or
  older); see [Upgrading](upgrading.md#release-signing).
- **Background upgrades.** The log is `<cache dir>/update.log`;
  `SONARLESS_AUTO_UPDATE=false` turns them off.
- **The agent skill looks outdated.** `sonarless-mcp skill list` shows each
  copy's version and state; `sonarless-mcp skill sync` updates the copies in
  your home dir, and `sonarless-mcp skill install --dir <dir>` a copy in a
  repository.
