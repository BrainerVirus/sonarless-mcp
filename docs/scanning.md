# Scanning and the server

## Scan

```sh
sonarless-mcp scan                     # detect, start the server, scan, wait for the quality gate
sonarless-mcp scan ../other-project    # another directory
sonarless-mcp scan --tests             # build-based scans: run the tests too (coverage)
sonarless-mcp scan --scanner gradle    # force cli, maven, gradle or dotnet
sonarless-mcp scan -D sonar.exclusions=**/gen/**   # extra analysis property (repeatable)
sonarless-mcp scan --fail-on-gate      # CI and scripts: exit 2 when the quality gate fails
sonarless-mcp scan --verbose           # stream the scanner's full output too
sonarless-mcp results                  # key metrics, saved to sonar-metrics.json
sonarless-mcp results -o metrics.json
sonarless-mcp project                  # detected root, key, name, scanner and where they came from
```

### Output

`scan` prints a short summary, not the scanner's output:

```text
Scanning /home/dev/shop
  project: shop (sonar-project.properties)
  name:    shop
  scanner: cli (sonar-scanner container)
  scm:     off (not a git repository); -D sonar.scm.disabled=false keeps it on
  log:     ~/.cache/sonarless-mcp/scans/shop.log
Running the scanner (--verbose streams its output)...
Scanner finished in 38s.
Waiting for SonarQube to process the report ..
Done. Quality gate: OK
  metrics:   new issues 3, issues 41, bugs 0, vulnerabilities 0, code smells 41, hotspots 2, coverage 0.0%, duplications 1.2%
  dashboard: http://localhost:9234/dashboard?id=shop
  issues:    the MCP tool search_sonar_issues_in_projects, or http://localhost:9234/project/issues?id=shop&resolved=false
```

The scanner's full output (build output too, for Maven, Gradle and .NET) is
saved to `<cache dir>/scans/<project key>.log`, replaced by each scan of
that project and readable by you only. `--verbose` streams it to the terminal
as well; the summary is the same everywhere, a terminal or CI, so pass
`--verbose` in CI if you want the full log in the job output. When the scanner
fails, `scan` shows the last 40 lines of the log and the error names the log
file.

### SCM (git blame)

The scanner reads git blame to date issues and find new code. When it could
not, `scan` sets `sonar.scm.disabled=true` and says why in the `scm:` line,
instead of a warning buried in the log:

- the project is not in a git repository;
- the scanner runs in a container (the CLI scanner, or the Maven or Gradle
  container when there is no wrapper or local tool), which mounts only the
  project root, and the git data is outside it: the git root is above the
  project root, or the project is a git worktree or submodule;
- the repository is a shallow clone (no blame data);
- a local build (wrapper, `mvn`, `gradle`, `dotnet`) and `git` is not on
  `PATH`.

A value you set always wins: `-D sonar.scm.disabled=false` (or `=true`), or
`sonar.scm.disabled` in the project's own settings (`sonar-project.properties`,
`pom.xml` `<properties>`, Gradle `sonar { properties { ... } }`).

### New code

The quality gate's conditions on new code (`new_coverage`, new duplication,
new issues) count from a baseline set by the project's new code definition. The
local server's default is `PREVIOUS_VERSION`: new code starts at the last
analysis with a different `sonar.projectVersion`. A project that never sets
that property keeps the version `not provided`, so its new code is everything
since its first local scan, however old, and new-code measures can look much
better (or worse) than the overall ones. Set `sonar.projectVersion` when
scanning to move the baseline, or copy CI's definition with
`sonarless-mcp remote sync <name>`. Agents read the definition, the baseline
date and the analysis history with the `sonarless_new_code` tool, and
`sonarless_scan` names the baseline and warns about this case.

The scanner container keeps the analyzers and JRE it fetches from
the server in `<cache dir>/scanner`, so only the first scan after a new
SonarQube version downloads them (about 300 MB); a later scan of a small
project takes about 40% less time ([Performance](performance.md#scanner-cache)).

When `scan` (or the agents' `sonarless_scan` tool) returns, SonarQube has
processed the report: the MCP tools already answer from the new analysis, so
there is nothing to poll for. That includes a key passed with
`-D sonar.projectKey=…`, which `scan` creates, waits for and reads the gate of.
A tool call on server `local` about a project that is being scanned right now
(for example sent in the same turn as the scan) waits up to 45 seconds for
the scan to end; if it is still running then, the answer comes from the
previous analysis and says so.

### Exit status

| Status | When |
|---|---|
| 0 | the scan finished, whatever the gate says (by default) |
| 1 | the scan itself failed (or a usage error); with `--fail-on-gate`, also when the gate could not be read |
| 2 | `--fail-on-gate` (or `SONARLESS_FAIL_ON_GATE=true`) and the quality gate failed (`ERROR`) |

By default a failing gate is a result, not an error: read it from the output,
from `results` or through the MCP tools (agents do). For CI and scripts that
should stop on a failing gate, pass `--fail-on-gate` or set
`SONARLESS_FAIL_ON_GATE=true` in the environment, `config.env` or the project's
`.sonarless.env`; `--fail-on-gate=false` overrides the setting for one run. A
passing gate, or a project with no gate (`NONE`), still exits 0. The agents'
`sonarless_scan` tool is not affected.

A failing gate with a [remote](remotes.md) configured that this project was
never synced from (or not in the last 30 days) also prints a hint on stderr:
CI may use another gate or rule sets, and `sonarless-mcp remote sync <name>`
copies them so local scans fail on what CI fails on. Without remotes nothing
is printed.

Scanners, picked per project:

- Maven: `./mvnw`, then `mvn`, then a Maven container;
- Gradle: `./gradlew`, then `gradle`, then a Gradle container (the SonarQube
  plugin is applied by an init script if the build does not declare it);
- .NET: `dotnet-sonarscanner`;
- everything else: the sonar-scanner CLI container (`SONARLESS_SCANNER_IMAGE`).

Build-based scans skip tests unless `--tests` (or `SONARLESS_SCAN_TESTS=true`).
A `shellcheck` binary in the plugins dir is mounted into CLI scans.

## Project key detection

First match wins:

1. `SONARLESS_PROJECT_KEY` (environment or `.sonarless.env`)
2. `sonar-project.properties`, then `.sonarcloud.properties`
3. explicit build config: `pom.xml` `<properties>`, Gradle `sonar { properties { ... } }` / `gradle.properties`, `package.json` `"sonar"`
4. `pyproject.toml` `[tool.sonar]`
5. .NET `SonarQube.Analysis.xml` / `Directory.Build.props`
6. CI pipelines (GitHub Actions, GitLab CI, Jenkinsfile, Azure Pipelines, Bitbucket, CircleCI): `-Dsonar.projectKey=…`, `/k:…`, `projectKey:`, so local keys match CI
7. build defaults: Maven `groupId:artifactId`, Gradle `group:rootProject.name`, `.sln` (else `.csproj`) name, `package.json` name, `go.mod` module (last path element, without a `/vN` suffix), `Cargo.toml` `[package]` name, `pyproject.toml` `[project]` or `[tool.poetry]` name (else `setup.cfg` `[metadata]` name), `composer.json` name
8. the directory name

`package.json`'s name counts only when the root is a JavaScript/TypeScript
project. When a `go.mod`, `Cargo.toml`, Python or `composer.json` manifest
names the project too, `package.json` is treated as tooling (release scripts,
linters) and its name drops below that manifest's, unless `package.json`
declares an entry point (`main`, `module`, `exports`, `bin`, `browser`,
`types`) or JS/TS source files outnumber that language's (dependency, build
output and hidden directories are not counted). `sonarless-mcp project` then
shows the source as, for example, `go.mod module; package.json is tooling`.
Maven, Gradle and .NET names already beat `package.json`, and a
`package.json` `"sonar"` block always counts.

The project root is the topmost Maven, Gradle or Sonar root under the git root,
so running from inside a module scans the whole build.

## Status

```sh
sonarless-mcp status          # containers, gateway, bridges, scans, idle stop
sonarless-mcp status --json
```

`status` shows the MCP engine and lists the server container, plus with the
`java` engine the local and remote MCP containers (state, image,
memory in use), the gateway (pid, port, uptime, and each workspace session with
its last request), the stdio bridges (`sonarless-mcp mcp`) still running, the
scans in progress, CLI or agent-started (`waiting` for the server, or
`scanning`), when the idle watcher stops everything, and the state of the MCP
server's [class-data archive](configuration.md#mcp-class-data-archive-appcds).
`--json` prints the same as JSON (`engine`, `engine_reason`, `docker`,
`containers`, `appcds`, `server_aot`, `gateway`, `shims`, `scans`, `idle`; some
only when they apply).

## Start, stop and reset

```sh
sonarless-mcp start           # start (or create) the SonarQube server
sonarless-mcp stop            # stop the server and every MCP container
sonarless-mcp stop --all      # ...and the gateway
sonarless-mcp reset --yes     # wipe this SonarQube version's history and start fresh
```

You rarely need `start`: the first scan or MCP request starts (or resumes) the
containers, and after `SONARLESS_IDLE_TIMEOUT` (default 30m) without MCP
calls, scans or web UI traffic, a background watcher stops them again. The
next request resumes them with their history. `SONARLESS_IDLE_TIMEOUT=0` keeps
them running.

### Stop and reset

`stop` stops the server, the local MCP container and every remote MCP
container of this instance, including one left from a removed remote (found by
its `sonarless-mcp.instance` label, never by name, so another
`SONARLESS_INSTANCE` is untouched). Data is kept. It leaves the gateway
running: it holds no container memory and connected clients expect it to
answer.

`stop --all` stops the gateway too, through its login service when setup
installed one for this config (systemd stops it until the next login, launchd
until the next login or `setup`). Claude Code starts it again on its next
connection; clients that rely on the login autostart wait for the next login,
`sonarless-mcp setup` or a manual `sonarless-mcp serve`. The login service is
one per user: if it was installed with another `SONARLESS_HOME`,
`SONARLESS_INSTANCE` or XDG dir, `stop --all` leaves it running and says so.

`reset --yes` deletes the current SonarQube version's scan history and starts a
fresh server. Without `--yes` it changes nothing.

The web UI is at `http://127.0.0.1:9234` (`SONARLESS_SERVER_PORT`), user
`admin`, password `admin` (`SONARLESS_ADMIN_USER`, `SONARLESS_ADMIN_PASS`).
