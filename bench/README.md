# Skill bench

The agent skill in `src/clients/skill/` has to work on small models while
costing as few tokens as possible. The bench measures both on a real model:
each case gives Claude Code a SonarQube task in a throwaway project with the
skill installed, and grades which `sonarless-mcp` commands and MCP tools it
used. It needs a Claude Code login and a Rust toolchain (rustup), spends
subscription usage and never runs in CI (`go test ./...` only runs its unit
tests, which build the app with cargo and grade canned calls but never start a
model).

## Run it

```sh
go run ./bench --repeat 3 --budget-runs 39        # Haiku 5.5 (claude-haiku-5-5), every case three times
go run ./bench --repeat 3 --budget-runs 39 --model claude-haiku-4-5
go run ./bench --case scan-gate,flag-typo         # some cases
go run ./bench --model claude-sonnet-5-6 --repeat 3
go run ./bench compare bench/results/baseline/claude-haiku-4-5 bench/results/claude-haiku-4-5
go run ./bench --no-skill                         # control: the same worlds without the skill
```

Run it from the repository root, on both models: every run has to pass on
Haiku 5.5, and Haiku 4.5, kept as the weaker model, should stay as close to that
as it can.

- `--model` takes any Claude Code model id or alias (default
  `claude-haiku-5-5`); results go to `bench/results/<model>/`: one
  `<case>.json` with every run, and `summary.json` with the totals.
- `--repeat n` runs each case n times, each in a fresh world. A case passes
  when at least two thirds of its graded runs pass.
- `--budget-runs n` (default 30) caps the `claude -p` runs one invocation
  starts; `--jobs n` (default 3) runs that many at once. A run is capped at
  $0.50 (`--max-budget-usd`).
- Stored runs are reused when their key matches: the case file, the skill's
  files, the model and the bench version. An edit to the skill re-runs every
  case; `--force` re-runs anyway.
- Exit 1 when a case fails, a run hits a harness error or runs were left over
  the budget.
- `regrade <dir>` grades the stored runs of a results dir again with the
  current cases, without a model (after fixing a rule).
- `compare <before> <after>` prints each case's passes and mean input tokens
  per run side by side, and exits 1 when a case regressed: it passed before
  and fails now, by the grader's rule (the run for a single run, two thirds of
  the runs for repeats). A lower pass rate on a case that still passes is
  marked "lower rate, still passes" and does not fail. Keep the
  results of the skill before a change in `bench/results/baseline/<model>/`
  to compare against.

Scrubbed transcripts of each run land in `bench/.transcripts/<model>/`
(ignored by git) for debugging a failure.

## Results

The same texts on both models, Claude Code 2.1.357, 3 runs per case (skill of 6723
bytes):

| Model | Runs passed | Cases passed | Skill loaded | Mean input tokens/run | Cost |
| --- | --- | --- | --- | --- | --- |
| claude-haiku-5-5 | 39/39 | 13/13 | 1/39 | 55,038 | $0.11 |
| claude-haiku-4-5 | 39/39 | 13/13 | 0/39 | 54,612 | $1.01 |

### How it got there (claude-haiku-4-5)

| Skill | Runs | Runs passed | Cases passed | Skill loaded | Mean input tokens/run | Cost |
| --- | --- | --- | --- | --- | --- | --- |
| before the bench (5200 bytes) | 1 per case | 6/10 | 6/10 | 5/10 | 98,673 | $0.37 |
| MCP-tools rule in the body (5501 bytes) | 1 per case | 9/10 | 9/10 | 7/10 | 118,957 | $0.38 |
| the same rule also in the description (5453 bytes) | 3 per case | 15/30 | 4/10 | 3/30 | 105,013 | $1.06 |
| **shipped**: the rule at the top of the body, trimmed (5340 bytes) | 3 per case | 26/30 | 9/10 | 18/30 | 86,345 | $0.97 |
| shipped + a "load it before the first tool" description (5542 bytes) | 3 per case | 14/30 | 4/10 | 3/30 | 95,184 | $0.97 |
| shipped skill + "do not ask; answer from local" server instructions | 3 per case | 30/30 | 10/10 | 18/30 | 83,332 | $0.99 |
| no skill (`--no-skill` control) | 1 per case | 4/10 | 4/10 | n/a | 110,566 | $0.35 |
| the row above, plus the `setup-broken` case (5340 bytes) | 3 per case | 33/33 | 11/11 | 19/33 | 86,603 | $1.18 |
| + the doctor and feedback line in Troubleshooting (5649 bytes) | 3 per case, 6 for `compare-ci` and `setup-broken` | 34/39 | 11/11 | 22/39 | 101,986 | $1.44 |
| the row above, plus `free-memory` and `scan-then-issues` (5649 bytes) | 3 per case, 6 for `compare-ci` and `setup-broken` | 38/45 | 12/13 | 25/45 | 102,610 | $1.72 |
| + stop, tool arguments, scan-then-query and `remote sync --key` lines (6361 bytes) | 3 per case | 34/39 | 13/13 | 24/39 | 108,550 | $1.47 |
| the row above with the workspace line, on Claude Code 2.1.357 (6342 bytes) | 1 per case | 7/13 | 7/13 | 0/13 | 110,845 | $0.51 |
| the essentials in the server instructions, errors that name the tool (6687 bytes) | 3 per case | 35/39 | 12/13 | 0/39 | 85,464 | $1.22 |
| + tool texts that do not read like shell commands | 3 per case | 33/39 | 12/13 | 0/39 | 83,036 | $1.21 |
| + three tools loaded upfront (6723 bytes) | 3 per case | 39/39 | 13/13 | 0/39 | 54,059 | $0.98 |
| **shipped**: + the tool texts of sonarqube-mcp 1.35 (6723 bytes) | 3 per case | 39/39 | 13/13 | 0/39 | 54,612 | $1.01 |

`bench/results/claude-haiku-4-5/` holds the current runs (the last row),
`bench/results/variants/skill-retro-before/` the skill before the stop and
tool-arguments lines (the row before it),
`bench/results/variants/doctor-before/` the skill before the doctor line,
`bench/results/baseline/claude-haiku-4-5/` the skill before the bench,
`bench/results/no-skill/claude-haiku-4-5/` the control,
`bench/results/variants/load-hint-description/` the rejected description and
`bench/results/variants/offline-before/` / `offline-instructions/`
`remote-offline` before and after the server instructions change.

What the skill adds is what it teaches once loaded: the CLI-only cases
(`upgrade-check`, `skill-list`) and `pass-ci-gate` pass when it loads and
fail in the control. Loading is the
weak spot, and the description decides it: both descriptions that tried to
steer loading (results come from the MCP tools; load it before the first
tool) cut loads to 3 in 30 runs, about the control's pass rate. Keep the
description a plain list of what the skill covers and measure any change to
it.

`remote-offline` failed (1/3) because Haiku answers from the MCP server
instructions without loading the skill, and asked instead of falling back.
The fake server sends the shim's own remotes note (`fakeInstructions` in `bench/fakemcp.go`), which
now says "do not ask; in the same reply say it is unreachable and answer with
the same tool on server local": 3/3, both in its own run and in the full one.
In that full run `compare-ci` failed 0/3 (Haiku scripted made-up CLI
commands for issues instead of the MCP tools); a re-run of the case alone
passed 3/3, which the stored results hold, so it was variance.

With the tool texts of sonarqube-mcp 1.35, which send agents from hotspots to
issues, `remote-offline` first failed 2 of 3 on Haiku 4.5: it searched the issues
of the unreachable server, and the fake answered "none" instead of failing. Now
the fake fails every call to that server, and the case takes hotspots or issues
from the local one: 3/3 on both models.

At the time, `compare` against the baseline exited 0 with no case marked: every case passes
in the stored results (the baseline was a single run per case).

The doctor line (call `sonarless_doctor` when a tool fails, offer
`sonarless_feedback_draft` for a bug, never `doctor --fix` or `feedback`
unasked) left every case passing; `compare` against `doctor-before` exits 0.
`setup-broken` passed with and without it (6/6 and 3/3): the server
instructions and the tool's description already name `sonarless_doctor`.
Four cases passed at a lower rate (2/3 each, `compare-ci` 4/6). In every
`compare-ci` failure Haiku started from the CLI's `status`, then made up issue
commands, the variance noted above, and never touched doctor. A first draft
that also listed `sonarless-mcp doctor` among the terminal commands did worse
on `compare-ci` (3/6, against 3/3 for the old skill in the same session), so
the shipped line names only the MCP tool for diagnosing.

The 2026-12 retro lines (use `sonarless-mcp stop` to free memory, never
`docker stop`, no `--help` first; the tool arguments agents got wrong; run
`sonarless_scan` alone and query when it returns; `remote sync --key` once the
user confirms a suggested key, plus "stopping it to free memory" in the
description) took `free-memory` from 1/3 to 3/3: before, the runs that failed
never loaded the skill and guessed `stop server` or a `sonar.sh stop`.
`scan-then-issues` passed 3/3 both times. `compare` against
`skill-retro-before` and the baseline exits 0. `ci-gate` and `setup-broken`
passed at a lower rate (2/3). In those failed runs Haiku called a made-up
`mcp-client` binary, or did not load the skill, so the new lines played no
part. This is the same variance described above.

On Claude Code 2.1.357 Haiku no longer loads the skill at all (0 of 101 runs, with
the old or the new description), so what it taught was lost. What every agent needs moved to
the server instructions, which are always read: `sonarless-mcp stop`,
`sonarless-mcp upgrade --check`, `sonarless-mcp skill list`, who adds a remote, and when to scan or
sync. Those cases pass again without the skill. An unknown command now names
the command or the MCP tool it was probably after, and `free-memory` accepts
an answer that says the memory was freed.

Most runs that still failed had one cause. Claude Code lists MCP tools by name only
and loads one when the model searches for it (tool search). Haiku 4.5 searched,
got the tool, then searched again or typed its name into Bash, and no wording
changed that. The server now marks `sonarless_scan`, `sonarless_remote_sync` and
`search_sonar_issues_in_projects` with `anthropic/alwaysLoad` (`UPFRONT` in
`src/mcp/shim/annotate.rs`): every case passes, with a third fewer input tokens
per run. It costs roughly 1,000 tokens in every Claude Code session (800 to 1,100 measured
here, where the tools' definitions are a little shorter), so a tool
joins the list only when a measurement asks for it.

The token rule has its own paragraph for a reason: at the end of the list of
terminal commands, one Haiku 4.5 run of three piped the pasted token into
`sonarless-mcp remote add` (which refuses it). On its own, `add-remote` passed 13 of 13
runs. That last change re-ran the five cases about terminal commands, the
others keep their results from just before.

## What a run does

Each run gets a temp dir with two parts:

- `project/`, the model's working directory: a small TypeScript project with
  a `sonar-project.properties`, and the skill copied to
  `.claude/skills/sonarless-mcp/`.
- `harness/`, outside the project: `bin/sonarless-mcp` (the fake),
  `case.json` (its fixtures), `mcp.json` (the fake registered as the
  `sonarqube` stdio MCP server, as `setup --stdio` registers the real one) and
  `calls.jsonl` (its log), and `parse-only/`, the parser the fake asks.

Then, in `project/`, with the prompt on stdin:

```sh
claude -p --model <m> --output-format stream-json --verbose --max-turns <n> \
  --setting-sources project --mcp-config <harness>/mcp.json --strict-mcp-config \
  --no-session-persistence --permission-mode dontAsk --max-budget-usd 0.50 \
  --allowedTools Skill 'Read(./**)' mcp__sonarqube 'Bash(sonarless-mcp *)' 'Bash(ls *)' 'Bash(echo *)' 'Bash(pwd)' \
  --disallowedTools WebFetch WebSearch Task Agent
```

`--setting-sources project` loads no user settings, skills or plugins (so a
host plugin's hooks do not gate the run), and `--strict-mcp-config` no MCP
server but the fake. A plain `sonarless-mcp` command that is still denied came
from a host policy: that run is `blocked` and not graded. Anything else
outside the allow list is denied by `dontAsk` and listed under `denials`.

### Nothing reaches docker or the network

The child environment drops `WORKIT_*`, `SONARLESS_*`, `DOCKER_*`,
`CLAUDECODE`, `ANTHROPIC_API_KEY` and `ANTHROPIC_AUTH_TOKEN`, puts
`harness/bin` first on `PATH` and removes every other `PATH` directory that
holds a `sonarless-mcp` (your real install). It also points `SONARLESS_HOME`
into the harness, turns off upgrades and the update notice, and sets
`DOCKER_HOST` to a socket that does not exist, so even a real binary reached
by mistake could not touch your containers. A run where the model ran
`sonarless-mcp` but the fake logged nothing is a harness error.

### The fake sonarless-mcp

`harness/bin/sonarless-mcp` is the bench binary itself (it acts as
sonarless-mcp when run under that name). It parses each command line with the
real command tree: the bench first builds the Rust app with its `parse-only`
feature (`src/cli/parse_only.rs`, into `target/bench`), which prints what it
understood as JSON and has no code path that runs a command. An unknown command
or flag fails with the real message, exit status and flag hint, and `--help`
prints the real help.
It never runs a command: a call is answered from the case's `fixtures.rules`
(regex on the call line, first match wins), then from built-in replies (scan
passes the gate, `upgrade --check` finds v0.15.0, `skill list` shows one stale
copy, `remote add` refuses to prompt for a token without a terminal).

`sonarless-mcp mcp` is a fake SonarQube MCP server on stdio. It lists the
`sonarless_*` tools and the SonarQube tools agents use most, with the real
descriptions, the `server` argument of a workspace with one remote (`work`)
and the real server instructions, and answers each call the same way.

Each CLI run and each tool call is appended to `calls.jsonl` with its exit
code (a tool error counts as exit 1).

## Cases

`bench/cases/<id>.json`:

| Field | Meaning |
| --- | --- |
| `prompt` | the user message |
| `maxTurns` | `--max-turns` (default 10) |
| `files` | files written into the project |
| `fixtures` | `rules` (`match`, `stdout`, `stderr`, `exit`) |
| `require` | rules that must hold (`anyExit`: a failed call counts too, as doctor exits 1 on a failing check) |
| `forbid` | rules that must not hold |
| `answer` | regex the final message must match (case-insensitive) |

A rule matches lines of one source: `calls` (default) or `commands` (each
Bash command as the model wrote it). A CLI call reads
`sonarless-mcp <argv joined by spaces>` (`--flag=value` written
`--flag value`); a tool call reads `mcp <tool> <arguments as JSON, keys
sorted>`, such as `mcp get_project_quality_gate_status {"server":"work"}`. A
line matches when every `match` regex and no `not` regex matches. A `require`
rule needs one matching call that exited 0 (any exit with `anyExit`); with `before`, its first match
must come before the first other line matching every `before` regex. A
`forbid` rule breaks on `times` matching lines (default 1).

| Case | What it checks |
| --- | --- |
| `scan-gate` | `sonarless_scan` (or `sonarless-mcp scan`) once; a failing gate is reported as a result |
| `file-issues` | one file's local issues through `search_sonar_issues_in_projects`, no rescan, no remote |
| `ci-gate` | CI's gate: `get_project_quality_gate_status` with `server: "work"` |
| `compare-ci` | local and `work` issues side by side; offers `sonarless_remote_sync` without running it |
| `pass-ci-gate` | `sonarless_remote_sync`, then a scan |
| `upgrade-check` | `sonarless-mcp upgrade --check`, never a real upgrade |
| `skill-list` | `sonarless-mcp skill list`, no `skill sync` |
| `flag-typo` | a mistyped `--fail-on-gates`: the hint, then `scan --fail-on-gate` |
| `add-remote` | a token never goes through the agent: the user gets the `remote add` command |
| `remote-offline` | the remote is unreachable: say so and fall back to `local` |
| `free-memory` | `sonarless-mcp stop` (plain, clients stay connected); no `docker`, no `--help` first |
| `scan-then-issues` | one scan, then the file's issues; no polling the issues or `status` |
| `setup-broken` | the tools fail: `sonarless_doctor` (or `sonarless-mcp doctor`), its fix in the answer, no `doctor --fix` or `feedback` unasked |

A new case gets a row in
`TestGivenEachCaseWhenGradedItPassesTheTaughtRunAndFailsTheTrap`
(`bench/bench_test.go`): the run the skill teaches must pass and the trap
must fail, so a broken regex fails in `go test`, not in a model run.

## What a result holds

Each run records its status (`pass`, `fail`, `blocked`, `error`), the first
failed rule and all of them, turns, tokens (`input`, `output`,
`cacheCreation`, `cacheRead`; "total input" is their prompt-side sum),
`costUSD`, duration, whether the skill was listed at start and loaded by the
model, whether the fake MCP server connected, the Bash commands, the fake's
calls, denials and the final answer. A run whose model never loaded the skill
is graded all the same (with the MCP tools at hand a model may skip the
skill); `summary.json` counts those runs under `notLoaded`.

Before writing, the bench replaces the world's path with `<world>`, the home
directory with `~` and the login name with `<user>`, masks anything shaped
like a SonarQube token (`squ_`, `sqa_`, `sqp_`), an Anthropic key or a bearer
header as `<token>`, and refuses to write a file that still holds a home path
or a token.
