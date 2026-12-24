# AGENTS.md

sonarless-mcp is one Rust binary that runs local SonarQube for AI agents: a
shared SonarQube server per machine, MCP tools over an HTTP gateway
(`sonarless-mcp serve`) or a stdio bridge (`sonarless-mcp mcp`), scans, remote
SonarQube servers and signed self-updates. `README.md` and `docs/` describe what
it does; this file holds what the code does not show.

It grew out of [gitricko/sonarless](https://github.com/gitricko/sonarless): keep
that credit in the README and LICENSE.

## Check your work

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
cargo test a_project_is_looked_up     # tests whose name contains this
go vet ./... && go test ./...         # after changing scripts/ or bench/
git config core.hooksPath .githooks   # once per clone: local commit-msg check
```

CI runs `cargo test` on Linux, macOS and Windows, and the Go tools' tests on the
first two. Join paths with `Path`, never with `/`, and guard platform-only code
with `#[cfg(unix)]` / `#[cfg(windows)]`.

## Finding your way

- `src/mcp/shim/` is the bridge; `src/mcp/gateway/` serves the same shim, one per
  workspace. A change to one usually reaches both.
- `src/native/` is the default MCP engine. `tools.json` and `instructions.txt`
  are SonarQube's own, word for word, and outputs and error texts mirror it:
  change what agents read in `src/mcp/shim/annotate.rs` instead.
- `src/cli/agent_tools.rs` has the `sonarless_*` tools,
  `src/clients/skill/SKILL.md` the skill that `setup` installs.
- `scripts/` and `bench/` are maintainer tools in Go, never shipped.
  `scripts/upstream/` is described in `docs/automation.md`, `scripts/perf/` in
  `docs/performance.md`.
- `install` is valid sh and PowerShell at once; it hands off to `install.sh` or
  `install.ps1`.

## Rules for the code

- Startup and memory are features: every open AI client keeps a bridge running.
  Do no work at start that a command does not need, use blocking threads (tokio
  only in the gateway and a signature check) and weigh a dependency by what it
  adds to the binary.
- In `mcp` mode stdout is the protocol. Code the shim can reach prints progress
  to stderr.
- Whatever several clients can do at once (create containers, refresh the token,
  update) takes a lock with `files::lock`.
- v0.24 and older, written in Go, can take over from this version and back
  (`sonarless-mcp upgrade --version <tag>`). Keep the names and formats of files,
  locks, container labels and spec hashes.
- Exit statuses are a contract: 0 success, 1 any error, 2 a failing quality gate
  under `sonarless-mcp scan --fail-on-gate`. Add a new number, never reuse one,
  and list it in the root `--help` and `docs/scanning.md`.
- A new `SONARLESS_*` variable goes in `config::KEYS` (a setting) or
  `config::OTHER_ENV` (environment only), so `sonarless-mcp --help` lists it.

## Tests must not touch the real machine

- Unit tests use temp dirs (`Config::for_test`), local listeners and fakes; no
  Docker, no network, no real home, no detached processes. `docker::command`
  refuses a docker outside the temp dir. Upgrade tests use `src/update/fake.rs`.
- By hand, give every run its own `SONARLESS_HOME`, `SONARLESS_INSTANCE`,
  `SONARLESS_SERVER_PORT`, `SONARLESS_MCP_PORT` and `SONARLESS_GATEWAY_PORT`, and
  remove only that instance's containers, volumes and network afterwards.
- Run `setup` only with a throwaway `HOME`: it edits the AI clients' configs.

## Changing what users or agents see

- Update the `docs/` page in the same change (`README.md` if the fast path
  changes), and the skill if agents should know. `src/cli/docs.rs` checks every
  `sonarless-mcp …` command in them; write a deliberately wrong one in plain
  text, not in code.
- Agents read the server instructions (`annotate.rs`) in every session, tool
  descriptions when they look for a tool, and the skill only if they open it. Put
  what every agent needs first in the instructions, say it once, and never let
  two of them disagree.
- Measure a change to the skill or to these texts with the bench, before and
  after ([bench/README.md](bench/README.md)): every run has to pass on
  claude-haiku-5-5, and claude-haiku-4-5 should stay as close to that as it can.
  It spends the user's Claude subscription, so say what it cost.

## Commits, PRs and releases

- [Conventional Commits](https://www.conventionalcommits.org/), checked by CI.
  The type decides the release: `feat` minor, `fix`/`perf`/`revert` patch, `!`
  major, others none.
- PRs land by squash merge and the subject gets ` (#N)`: at most 100 characters
  with it. A PR with one commit takes that commit's subject, not the PR title.
- A push to `main` releases by itself. Never edit `CHANGELOG.md`, tag or publish
  by hand. Read [docs/releasing.md](docs/releasing.md) before touching
  `release.yml`, `build.yml`, the installers or `src/update/`: installed
  binaries depend on them.

## Security

Vulnerabilities go through private GitHub advisories ([SECURITY.md](SECURITY.md)):
never discuss one in a public issue or PR before its fix is released.
