---
name: sonarless-mcp
description: Runs and manages the local SonarQube through sonarless-mcp. Scans the workspace, checks issues, quality gates, coverage and hotspots, compares local results with a remote/CI SonarQube server, adds or updates remote servers, copies CI's rules, stops SonarQube to free memory, checks for a newer sonarless-mcp or outdated copies of this skill, and troubleshoots the setup. Use when the user mentions sonarless, sonarless-mcp, SonarQube, Sonar issues, code smells, quality gate, coverage, hotspots, or "what did CI find".
---
<!-- managed by sonarless-mcp setup: updated automatically; changes here are overwritten -->

# sonarless-mcp

**Read issues, hotspots, measures and quality gates only with the `sonarqube` MCP tools** (`search_sonar_issues_in_projects`, `search_security_hotspots`, `get_project_quality_gate_status`, `get_component_measures`, `show_rule`, …), on CI's server too. No `sonarless-mcp` command lists issues, hotspots or a remote's results: never guess one.

The `sonarqube` MCP server is sonarless-mcp: one shared local SonarQube per machine, plus **remote** servers such as the company CI.

## MCP tools

- Every SonarQube tool takes **`server`**: `local` (default — the working copy as last scanned) or a remote's name (what CI found, on the remote's default branch).
- `projectKey` defaults to this workspace's project. If the tools take a **`workspace`** argument (one connection for several projects), pass the absolute path of the project directory on every call. If one still requires a key, get it with `sonarless-mcp project`.
- Arguments: arrays as JSON arrays, booleans as booleans. Issues: `projectKeys`, or `files` (`["<project>:<path>"]`) without `projectKeys`; `inNewCodePeriod`, `issueStatuses`, `severities` (`INFO`…`BLOCKER`). Hotspots: `projectKey` (a string), `sinceLeakPeriod`, `status`. Measures: `metricKeys`.
- **sonarless_scan** — scan the workspace (1–5 min) and get the quality gate. Local results only change when you scan: run it after code changes, not to read results. Run it alone; its results are ready when it returns, so query them then, never poll.
- **sonarless_remote_sync** — copy a remote's quality gate, rule sets and new-code definition to the local server so local scans pass/fail like CI. Follow with `sonarless_scan`.
- **sonarless_status** — containers and memory, gateway sessions, running scans (check before starting one), remotes and whether they're reachable now.
- **sonarless_project** — project key/name, where they came from, which servers have the project.
- **sonarless_new_code** — what counts as new code on a server and since when; read it when `new_*` measures look wrong.

Call these as MCP tools. Their terminal forms are `sonarless-mcp scan`, `sonarless-mcp remote sync <name>`, `sonarless-mcp status` and `sonarless-mcp project`.

## Typical flows

- "What's wrong with my code?" → `sonarless_scan`, then the tools with `server: "local"`.
- "What did CI find?" → the tools with `server: "<remote>"`. "Compare with CI" → the same tool once with `local` and once with the remote. Differences usually mean different code (CI analyzed another commit — check `git fetch`) or different rules/gate: offer `sonarless_remote_sync`, don't run it unasked.
- "Will this pass CI's gate?" → `sonarless_remote_sync`, then `sonarless_scan`.
- A failing gate is a result, not an error: report its failing conditions.

## Terminal commands

Use these as listed; don't read `--help` first.

Free memory or stop SonarQube: `sonarless-mcp stop` (clients stay connected; `--all` also stops the gateway). Never `docker stop` or `docker rm` its containers.

Run these yourself when asked; they change nothing: `sonarless-mcp upgrade --check` (is a newer release out), `sonarless-mcp skill list` (each installed copy of this skill, its version and state), `sonarless-mcp version`, `sonarless-mcp status` (`--json` for details), `sonarless-mcp remote list`, `sonarless-mcp setup --list`.

Only when the user asks for the change: `sonarless-mcp upgrade` (it also upgrades itself in the background), `sonarless-mcp skill sync` (update stale copies), `sonarless-mcp setup` (register in AI clients), `sonarless-mcp config` (settings, e.g. `SONARLESS_SONARQUBE_VERSION` to match CI; `sonarless-mcp --help` lists every `SONARLESS_*` variable).

Tokens never go through chat. Even when the user pastes one, never put it in a command: give them these to run in their own terminal:

- Add a remote: `sonarless-mcp remote add <name> --url <url> [--branch <branch>]` (hidden token prompt; needs a **User token** `squ_…`, not an analysis token).
- Change it: `sonarless-mcp remote update <name> --token` / `--url <url>` / `--branch <branch>`; remove it: `sonarless-mcp remote remove <name>`.

A remote change applies to the next MCP request; if the client still lists the old `server` choices, reconnect the MCP server.

## Troubleshooting

- A tool fails or the setup seems broken: call `sonarless_doctor` and give the user each failing check's fix (`sonarless-mcp doctor --fix` applies the safe ones; only when asked). A sonarless-mcp bug: offer `sonarless_feedback_draft`; the user sends it with `sonarless-mcp feedback`, never without their yes.
- Remote unreachable: the user is probably off the VPN/network. Say so and answer from `local` in the same reply.
- Remote "cannot be used" or `bad redirect`: its server redirects somewhere unusable. Give the user the message; the server's redirect or the remote's URL needs correcting.
- Remote token rejected: the user runs `sonarless-mcp remote update <name> --token`.
- First call slow: SonarQube is starting (it stops after `SONARLESS_IDLE_TIMEOUT`, default 30 min, unused).
- Project not found on a server: scan it locally, or it isn't analyzed on that remote. If the error suggests a key on the remote, ask the user; once they confirm it, `sonarless-mcp remote sync <name> --key <key>` (or `sonarless_remote_sync` with `key`).
- Exit status of `sonarless-mcp scan`: 0 even when the gate fails, unless `--fail-on-gate` (or `SONARLESS_FAIL_ON_GATE=true`, meant for CI and scripts) makes a failing gate exit 2; exit 1 is a failed scan.
- `sonarless-mcp upgrade` refused a release (signature or checksum check failed): the installed binary is unchanged; tell the user, don't work around it. `--allow-unsigned` is only for deliberately going back to a release from before signing (v0.8.1 or older).
- A usage error names the flag you probably meant (`did you mean --tests?`): retry with it; `sonarless-mcp <command> --help` lists the rest.
- Terminal says `sonarless-mcp` not found right after install: `rehash` (zsh), `hash -r` (bash), or a new tab (Warp).
