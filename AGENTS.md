# AGENTS.md

Guidance for AI agents (and humans) working on sonarless-mcp.

## What this is

A single Rust binary that runs local SonarQube for AI agents: one shared
SonarQube server and one shared SonarQube MCP server (Streamable HTTP) per
machine, an HTTP gateway (`sonarless-mcp serve`) most clients connect to and a
stdio bridge (`sonarless-mcp mcp`) for the rest, project key detection, scans
for any build system, remote SonarQube servers, an idle watcher, signed
self-update, an agent skill, and a setup wizard that registers the MCP server
in AI clients. It grew out of
[gitricko/sonarless](https://github.com/gitricko/sonarless); keep that credit
in the README and LICENSE.

## Layout

| Path | Owns |
|---|---|
| `src/main.rs`, `build.rs` | `main`; the version, commit and date a release build stamps |
| `src/cli/` | CLI commands (clap): `mod.rs` holds the registry (`VERBS`), what every command shares (`Env`), exit statuses and `main`; one file per command; `agent_tools.rs` the `sonarless_*` MCP tools, `hints.rs` usage errors, `notice.rs` the terminal update notice, `scrub.rs` what a feedback draft may contain; `docs.rs` tests the docs against the command tree; `parse_only.rs` the skill bench's parser (feature `parse-only`, never released) |
| `src/config.rs` | layered settings: defaults < user `config.env` < project `.sonarless.env` < env |
| `src/files.rs`, `http.rs` (`http/`), `gofmt.rs`, `process.rs` | locks and atomic private writes; the only HTTP agent (TLS, proxies, redirects); Go's duration and time formats, which the files on disk use; starting programs, with a time limit |
| `src/docker.rs` | thin `docker` CLI wrapper (no SDK) |
| `src/sonar/` | SonarQube API client, server container lifecycle, AOT caches, shared token |
| `src/mcp/` | shared MCP containers and their AppCDS archive (`cds.rs`); `shim/` the stdio bridge (proxy, cache, per-server routing and defaults); `gateway/` the HTTP gateway that serves the same shim per workspace to direct clients |
| `src/native/` | the default MCP engine: the upstream tools/list verbatim (`tools.json`) and each tool reimplemented on the SonarQube Web API, mirroring the upstream output and error texts |
| `src/project.rs` | project root + key detection from every config source |
| `src/scan/` | cli / maven / gradle / dotnet scanners |
| `src/idle/` | activity stamp, idle watcher, process records, detached spawning |
| `src/update/` | release check, Sigstore- and checksum-verified, smoke-tested atomic self-replace, the one-day soak of background upgrades, the upgrade state file |
| `src/remote/` | remote SonarQube servers (remotes.json + private token files) |
| `src/clients/` | AI client detection, config editing (direct HTTP entry or stdio bridge per client), gateway login autostart (systemd, launchd, Windows Run key), the embedded agent skill (`skill/SKILL.md`) |
| `src/tui.rs` | the setup picker |
| `docs/` | user docs, one page per topic; `README.md` stays the fast path and links them |
| `scripts/upstream/` | (Go) the daily upstream check, live smoke test and PR/issue publisher (`go run ./scripts/upstream`); with `.github/dependabot.yml`, `dependabot-automerge.yml`, `upstream.yml` and `ci-failure-issue.yml` it is described in `docs/automation.md` |
| `scripts/perf/` | isolated memory and startup measurements (`SONARLESS_INSTANCE=perftest` only; each script refuses any other instance or a `SONARLESS_HOME` outside `PERF_DIR`); method and numbers in `docs/performance.md` |
| `bench/` | (Go) the weak-model skill bench (`go run ./bench`, never in CI): a fake sonarless-mcp CLI and MCP server, cases and stored results |
| `install` | single entry script, valid sh and PowerShell; hands off to the platform installer |
| `install.sh`, `install.ps1` | platform installers (download, verify, install, then `setup`) |

## Develop

```sh
cargo build
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
go vet ./... && go test ./...         # the maintainer tools in scripts/ and bench/
git config core.hooksPath .githooks   # once per clone: local commit-msg check
```

- `rust-toolchain.toml` pins the compiler; rustup installs it on the first
  cargo call.
- Must build and pass tests on Linux, macOS and Windows (CI runs all three).
  Join paths with `Path`, never with `/`; guard platform-only behavior with
  `#[cfg(unix)]` / `#[cfg(windows)]`.
- Startup and memory are features: every open AI client keeps a bridge
  running. Do no work at start a command does not need, use blocking threads
  (tokio only inside the gateway and a signature check), and weigh a new
  dependency by what it adds to the binary.
- A Go version (up to v0.24) can take over from this one and back
  (`upgrade --version`), so names and formats of files, locks, container labels
  and spec hashes stay as it wrote them.
- Unit tests never need Docker or the network; use temp dirs
  (`Config::for_test`), a local listener and fakes. `docker::command` refuses,
  in a test, any docker outside the temp dir; detached processes are never
  started from a test. Never read or write the real home.
- Live checks against Docker must be isolated from a real install:
  `SONARLESS_HOME=<tmp> SONARLESS_INSTANCE=<name> SONARLESS_SERVER_PORT=<p> SONARLESS_MCP_PORT=<p>`,
  and remove only the containers, volumes and network of that instance afterwards.
- Never run `setup` against your real client configs or start a gateway on the
  default port while testing (set `SONARLESS_GATEWAY_PORT` and
  `SONARLESS_HOME`).
- In `mcp` mode stdout is the MCP protocol: never print to stdout from code the
  shim can reach; progress goes to stderr.
- Anything several clients can do at once (create containers, refresh the
  token, update) takes a lock via `files::lock`.
- Changing user-visible behavior or settings: update the `docs/` page (and
  `README.md` if the fast path changes) in the same change, and
  `src/clients/skill/SKILL.md` if agents should know about it. A new
  `SONARLESS_*` variable goes in `config::KEYS` (a setting) or `config::OTHER_ENV`
  (environment only), so `sonarless-mcp --help` lists it.
- A change to `src/clients/skill/SKILL.md` is measured with the skill
  bench before and after: `go run ./bench` (Haiku by default; it runs
  `claude -p` on your Claude Code login and spends subscription usage), then
  `go run ./bench compare bench/results/baseline/claude-haiku-4-5 bench/results/claude-haiku-4-5`.
  The bench's sonarless-mcp is a fake on `PATH` that never calls docker or the
  network; see [bench/README.md](bench/README.md). Keep the skill accurate:
  trim it, never teach a command the CLI does not have.
- `src/cli/docs.rs` parses every `sonarless-mcp …` command line
  in code spans and fenced blocks of `README.md`, `AGENTS.md`, `docs/` and the
  skill against the real command tree, and fails with `file:line` on an unknown
  command or flag. Write a deliberately wrong command line in plain text, not
  in code.

## Commits and releases

- Commits follow [Conventional Commits](https://www.conventionalcommits.org/)
  (`feat:`, `fix:`, `perf:`, `refactor:`, `docs:`, `test:`, `ci:`, `build:`,
  `chore:`); CI enforces it with commitlint.
- PRs land by squash merge: the subject gets ` (#N)` appended and is linted
  again on `main` before a release, with a 100-character header limit. A PR
  with one commit squashes to that commit's subject, not the PR title. CI
  (`.github/scripts/lint-squash-subject.sh`) lints the subject as it will
  land: reword the commit or title, or merge with an explicit subject.
- Releases are fully automated: every push to `main` runs CI, then
  semantic-release picks the version from the commits since the last tag
  (`feat` → minor, `fix`/`perf` → patch, `!` or `BREAKING CHANGE:` → major),
  updates `CHANGELOG.md`, tags `vX.Y.Z` and publishes the GitHub Release with
  generated notes, binaries for linux/darwin/windows × amd64/arm64,
  `checksums.txt` and its cosign keyless signature
  `checksums.txt.sigstore.json`.
- `release.yml` has three jobs on purpose: `plan` finds the version, `build`
  compiles without secrets or write access, and `release` signs and publishes
  without running cargo. Compiling runs code of every crate, so never move it
  next to a token or the signing identity (`upstream.yml` is split the same way).
- The signature's identity is `release.yml` on `refs/heads/main` (semantic-release
  runs on the push to main). `src/update/signature.rs` and the install
  scripts pin it: renaming the workflow, moving releases to a tag-triggered
  workflow or signing anything else changes it, and then every installed binary
  refuses the new release. Change all three together, and only with a release
  path for binaries already out there.
- `.goreleaser.yaml` builds all six platforms with cargo-zigbuild on a macOS
  runner (the macOS binaries need Apple's SDK). What builds the signed files is
  pinned: zig and cargo-zigbuild by hash in `.github/release/requirements.txt`,
  crates by `Cargo.lock`, the compiler by `rust-toolchain.toml`.
- Never edit `CHANGELOG.md` by hand, create tags, or publish releases manually.
- Installed binaries upgrade themselves from those releases (`src/update`):
  checked daily, installed once a release is a day old. The archive names in
  `.goreleaser.yaml` (`sonarless-mcp_<os>_<arch>`), `checksums.txt` and the
  `version` subcommand (the upgrade smoke test, with `--version` as fallback)
  are a contract with the installers and the upgrader, so don't change them.
- Upgrade tests run against `src/update/fake.rs`; never let a test replace a
  real binary or reach GitHub.
- Exit statuses are a contract with CI and scripts: 0 success, 1 any error, 2
  a failing quality gate under `sonarless-mcp scan --fail-on-gate`
  (`src/cli/scan.rs`, listed in the root `--help` and
  `docs/scanning.md`). Add a new one there, never reuse a number.

## Security

Vulnerabilities are reported privately through GitHub security advisories, as
[SECURITY.md](SECURITY.md) describes; never discuss one in a public issue or
PR before its fix is released.
