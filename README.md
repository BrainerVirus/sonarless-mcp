<p align="center"><img src="docs/img/banner.svg" alt="sonarless-mcp: local SonarQube for every AI agent on your machine" width="100%"></p>

# sonarless-mcp

Local SonarQube for any project, built for AI agents: **one** shared SonarQube
server and **one** shared SonarQube MCP server (the tools of SonarSource's
[sonarqube-mcp](https://github.com/SonarSource/sonarqube-mcp-server), answered
natively or by its container) per machine, used by every client (Claude Code, Grok Build (Cursor), opencode,
VS Code, Codex) at once. Single binary for Linux, macOS and Windows.

> **Standing on the shoulders of [gitricko/sonarless](https://github.com/gitricko/sonarless).**
> sonarless had the great idea: SonarQube without a hosted server, just Docker
> and one command. sonarless-mcp is a rewrite of that idea in Rust, reshaped around
> agents using SonarQube through MCP. If you just want scans in a shell or a
> GitHub Action, use the original — and give it a ⭐.

## What's different from sonarless

| | sonarless | sonarless-mcp |
|---|---|---|
| Runs on | bash + jq + curl (Linux/macOS) | single Rust binary (Linux/macOS/Windows) |
| MCP | — | one shared MCP server for all clients (native, or the sonarqube-mcp container), reached directly over HTTP through one gateway (or a stdio bridge), project key filled in per workspace |
| Project key | directory name | `sonar-project.properties`, `.sonarcloud.properties`, Maven, Gradle (Groovy/Kotlin), `pyproject.toml`, .NET, CI pipelines, `package.json` (JS/TS projects), `go.mod`, `Cargo.toml`, `setup.cfg`, `composer.json` |
| Scanner | sonar-scanner CLI | CLI, Maven, Gradle or dotnet-sonarscanner, picked per project |
| Resources | server runs until stopped | stops itself after 30 min unused, resumes on next use |
| Server version | fixed in script | `SONARLESS_SONARQUBE_VERSION` in a config file (e.g. to match your CI) |
| Scan history | lost when the container is recreated | kept in per-version named volumes |
| Remote servers | — | ask about your CI's SonarQube too, and make local scans judge like it |

## Install

Requires Docker (Docker Desktop on macOS and Windows). Tell your AI agent:

```text
Install sonarless-mcp: https://raw.githubusercontent.com/BrainerVirus/sonarless-mcp/main/install
```

or run the same script yourself.

**Linux / macOS**

```sh
curl -fsSL https://raw.githubusercontent.com/BrainerVirus/sonarless-mcp/main/install | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/BrainerVirus/sonarless-mcp/main/install | iex
```

The installer downloads the release for your OS and CPU, verifies its checksum
(and its signature when `cosign` is installed), puts the binary on your PATH
and opens the client picker. Options, `cargo install`, PATH details and
uninstalling: [docs/install.md](docs/install.md).

## Set up your AI clients

The installer runs this for you; run it again any time:

```sh
sonarless-mcp setup                          # picker: installed clients preselected
sonarless-mcp setup --clients claude,cursor  # no picker (scripts, agents)
```

```text
Register the SonarQube MCP server in:

  Select all available
  Clear all

› [x] Claude Code · detected
  [x] Grok Build (Cursor) · already configured
  [ ] VS Code · not installed
  [x] opencode · detected
  [ ] Codex · not installed

↑/↓ move · space toggle · a all · n none · enter confirm · esc cancel
```

Setup registers a `sonarqube` MCP server in each client you pick (or
`sonarqube-local` when you already have a `sonarqube` entry of your own) and
installs a short agent skill. Restart the clients. Most connect directly over
HTTP to one local gateway; Grok Build, VS Code and Codex need
`SONARLESS_MCP_TOKEN` in your shell for that, and setup prints the line to add.
How it works, the gateway, the tools agents get and the skill:
[docs/clients.md](docs/clients.md).

<p align="center"><img src="docs/img/gateway.svg" alt="Five AI clients send tool calls to one local gateway, which forwards them to one shared SonarQube server" width="100%"></p>

## First scan

Ask your agent "what does SonarQube say about this project?", or in a
terminal, inside the project:

```sh
sonarless-mcp scan       # detect the project, start SonarQube, scan, print the quality gate
sonarless-mcp results    # key metrics, saved to sonar-metrics.json
sonarless-mcp status     # what is running and how much memory it takes
sonarless-mcp doctor     # something wrong? every check, with the command that fixes it
```

The first run pulls the SonarQube images (a few GB). The server stops itself
after 30 minutes unused and resumes on the next request, history intact.
Scanners, project key detection, exit status (`scan --fail-on-gate` for CI),
`stop` and `reset`: [docs/scanning.md](docs/scanning.md).

Found a bug? `sonarless-mcp feedback` drafts the GitHub issue, scrubbed of
your paths, names, remote URLs and tokens, and shows it before sending.

### Fast: the native MCP engine

sonarless-mcp answers the 17 SonarQube MCP tools itself, from SonarQube's Web
API, with no MCP container. SonarSource's sonarqube-mcp, a Java server in its
own container, stays available for the toolsets the native engine doesn't
cover:

```sh
sonarless-mcp config set SONARLESS_MCP_ENGINE java
```

| | `java` | `native` (default) |
|---|---|---|
| First tool call after the idle stop | 5.5 s | 0.035 s (~157x) |
| Memory for the MCP tools | 178 MiB | 0 extra |
| Download | 572 MB image | none |

<p align="center"><img src="docs/img/engine-race.svg" alt="After the idle stop the java engine answers its first tool call in 5.5 s, the native engine in 0.035 s" width="100%"></p>

Details and the comparison:
[docs/configuration.md](docs/configuration.md#mcp-engine).

To compare with your CI's SonarQube and make local scans judge like it:

```sh
sonarless-mcp remote add work --url http://sonar.internal:9000 --branch develop   # token: hidden prompt
sonarless-mcp remote sync work
```

More in [docs/remotes.md](docs/remotes.md).

## Upgrading

```sh
sonarless-mcp upgrade            # install the latest release now
sonarless-mcp upgrade --check    # is there a newer one?
sonarless-mcp version
```

Installed releases also upgrade themselves in the background once a newer
release is a day old, and every release is signed and checked before it
replaces the binary. Pinning, downgrades, the update notice and release
signing: [docs/upgrading.md](docs/upgrading.md).

## Documentation

- [Install](docs/install.md): installer options, PATH, `cargo install`, uninstall
- [How it works](https://brainervirus.github.io/sonarless-mcp/): an animated, illustrated tour in five scenes ([source](docs/how-it-works.html))
- [AI clients](docs/clients.md): setup, the gateway, agent tools, the agent skill
- [Scanning and the server](docs/scanning.md): scan, results, project key detection, status, stop, reset
- [Remote servers](docs/remotes.md): add, update, import, sync with CI
- [Configuration](docs/configuration.md): every setting, file locations, SonarQube versions
- [Upgrading](docs/upgrading.md): upgrade, background upgrades, release signing
- [Troubleshooting](docs/troubleshooting.md): `sonarless-mcp doctor` checks everything and prints the fix for each problem
- [Dependency automation](docs/automation.md): how dependency and upstream updates merge, release or open an issue, and the maintainer setup
- [Releasing](docs/releasing.md): how a push to `main` becomes a signed release
- [Performance](docs/performance.md): the memory and startup measurements behind the heap and JVM defaults, the MCP class-data archive and the native MCP engine

`sonarless-mcp --help` lists every command and every `SONARLESS_*` variable;
`sonarless-mcp <command> --help` describes one command.

## Contributing

Conventional Commits drive fully automated releases (semantic-release); see [AGENTS.md](AGENTS.md) for the rules
and [docs/releasing.md](docs/releasing.md) for the release flow.

The agent skill is measured on a small model with a local bench
(`go run ./bench`, never in CI); see [bench/README.md](bench/README.md).

## Security

Report vulnerabilities privately, never in a public issue: see
[SECURITY.md](SECURITY.md) for supported versions and how to report.

## Credits

- [gitricko/sonarless](https://github.com/gitricko/sonarless) — the original
  idea and CLI this project grew from (MIT).
- [SonarSource/sonarqube-mcp-server](https://github.com/SonarSource/sonarqube-mcp-server) — the MCP server this shares.

MIT licensed; see [LICENSE](LICENSE), and [NOTICE](NOTICE) for third-party code.
