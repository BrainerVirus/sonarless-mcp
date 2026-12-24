# Configuration

```sh
sonarless-mcp config          # every setting, its value and where it came from
sonarless-mcp --help          # every SONARLESS_* variable with its default
```

Settings are layered, lowest first:

1. built-in defaults;
2. the user file `config.env` in the config dir ([below](#files));
3. the project file `.sonarless.env` in the project root, for the per-project
   settings only (the server is shared by every project; a machine-wide key
   there, such as a port, is ignored with a warning that names the file and
   the `config set` command that sets it machine-wide, printed once by every
   command run in the project, and `doctor` reports it as a warning);
4. environment variables.

Change settings from the command line, or edit the files by hand:

```sh
sonarless-mcp config                                   # every setting, its value and where it comes from
sonarless-mcp config get SONARLESS_IDLE_TIMEOUT        # one effective value
sonarless-mcp config set SONARLESS_IDLE_TIMEOUT 45m    # write it to config.env
sonarless-mcp config set --project SONARLESS_PROJECT_KEY acme_web   # this project's .sonarless.env
sonarless-mcp config unset SONARLESS_IDLE_TIMEOUT      # back to the default
```

`config set` checks the value as sonarless-mcp does on every start and refuses
a bad one without touching the file; it replaces the key's line and keeps the
rest of the file. Flags go before the key; everything after it is the value.
A variable set in your environment still wins over the file, and `config set`
says so.

`config.env` and `.sonarless.env` hold `KEY=value` lines:

```sh
# config.env: match the SonarQube version your CI uses
SONARLESS_SONARQUBE_VERSION=26.12.0.136340-community
SONARLESS_IDLE_TIMEOUT=30m
```

An unknown key in either file is ignored with a warning.

Typed settings are checked on every start and by `config set`:

| Settings | Valid values |
|---|---|
| `SONARLESS_SERVER_PORT`, `SONARLESS_MCP_PORT`, `SONARLESS_GATEWAY_PORT` | a port number, 1 to 65535 |
| `SONARLESS_MCP_READ_ONLY`, `SONARLESS_MCP_APPCDS`, `SONARLESS_SERVER_AOT`, `SONARLESS_MCP_AGENT_TOOLS`, `SONARLESS_AUTO_UPDATE`, `SONARLESS_UPDATE_NOTICE`, `SONARLESS_SCAN_TESTS`, `SONARLESS_FAIL_ON_GATE` | `true` or `false` (also `1`/`0`, `t`/`f`, `TRUE`/`FALSE`, `True`/`False`) |
| `SONARLESS_IDLE_TIMEOUT` | a duration such as `30m` or `1h30m`, a bare number of minutes, or `0` to never stop |
| `SONARLESS_WEB_HEAP`, `SONARLESS_CE_HEAP`, `SONARLESS_SEARCH_HEAP` | a heap size such as `256m` or `1g` |
| `SONARLESS_MCP_ENGINE` | `java` or `native` |
| `SONARLESS_SCANNER` | `cli`, `maven`, `gradle`, `dotnet`, or empty to detect the build |

`config set` refuses a value outside these. A bad value already in a file or
the environment does not stop sonarless-mcp: it prints a warning naming the
setting, the value and where it came from, and uses the default instead.

Ports are the exception. An invalid `SONARLESS_SERVER_PORT`,
`SONARLESS_MCP_PORT` or `SONARLESS_GATEWAY_PORT` from the environment,
config.env or a project's .sonarless.env is an error (exit 1) naming the
setting, the value and where it came from. sonarless-mcp never falls back to
the default port, because a second install or a test isolated on its own
ports would then reach your real one. These commands still run, so you can
see and repair the value:

- `sonarless-mcp config` and `config get <SETTING>` print the bad value as it
  is, then exit 1.
- `config set <SETTING> <port>` and `config unset <SETTING>` fix it.
- `sonarless-mcp doctor` reports one failing `config.<SETTING>` check for
  each bad port, with its fix, and exits 1. It skips the other checks and
  `--fix` repairs nothing until the port is fixed.

Every other command stops before it starts or reaches anything.

## Settings

| Setting | Default | |
|---|---|---|
| `SONARLESS_SONARQUBE_VERSION` | `26.12.0.136340-community` | `sonarqube` image tag |
| `SONARLESS_SERVER_PORT` | `9234` | web UI and API port (127.0.0.1) |
| `SONARLESS_ADMIN_USER` / `SONARLESS_ADMIN_PASS` | `admin` / `admin` | local admin |
| `SONARLESS_MCP_PORT` | `9235` | shared MCP container port (127.0.0.1), `java` engine only |
| `SONARLESS_MCP_ENGINE` | `native` | what answers the SonarQube MCP tools: `native` answers them inside sonarless-mcp from the SonarQube Web API, with no MCP container; `java` runs the sonarqube-mcp container, and is what the default turns into when `SONARLESS_MCP_TOOLSETS` asks for a toolset native lacks ([below](#mcp-engine)) |
| `SONARLESS_MCP_IMAGE` | `sonarsource/sonarqube-mcp:latest` | SonarQube MCP server image |
| `SONARLESS_GATEWAY_PORT` | `9233` | gateway that HTTP clients connect to (127.0.0.1); re-run `setup` after changing it |
| `SONARLESS_MCP_TOOLSETS` | `coverage,duplications,issues,measures,projects,quality-gates,rules,security-hotspots` | comma-separated MCP toolsets to enable; see [MCP toolsets](#mcp-toolsets) |
| `SONARLESS_MCP_READ_ONLY` | `false` | disable the MCP write tools |
| `SONARLESS_MCP_JAVA_OPTS` | `-Xmx64m -XX:+UseSerialGC -XX:TieredStopAtLevel=1 -XX:ReservedCodeCacheSize=32m -XX:MaxMetaspaceSize=128m -Xss512k` | JVM options of the shared MCP server (`JAVA_TOOL_OPTIONS`), about 200 MiB instead of ~300 with the same tool latency; `none` keeps the JVM defaults; measured in [Performance](performance.md#mcp-jvm-native-memory) |
| `SONARLESS_MCP_APPCDS` | `true` | start the MCP server from a class-data archive built in the background for its image and JVM options: ready in about 2 s instead of 3.5 to 4, about 30 MiB less memory; `false` neither builds nor uses one ([below](#mcp-class-data-archive-appcds)) |
| `SONARLESS_SERVER_AOT` | `true` | start SonarQube's web server and compute engine from JDK AOT caches each JVM writes when the server stops: a restart is ready in about 19 s instead of 30 on the measured machine; `false` neither writes nor uses them ([below](#sonarqube-aot-caches)) |
| `SONARLESS_IDLE_TIMEOUT` | `30m` | stop the containers after this long unused; a bare number is minutes; `0` keeps them running |
| `SONARLESS_WEB_HEAP` / `SONARLESS_CE_HEAP` / `SONARLESS_SEARCH_HEAP` | `256m` / `384m` / `256m` | Java heaps of SonarQube's web server, compute engine and Elasticsearch (SonarQube's own: 512m each); raise `SONARLESS_CE_HEAP` if a big project's report fails with OutOfMemoryError. Changing one recreates the server container; its data is kept. The 256m Elasticsearch heap is [measured](performance.md#elasticsearch-heap-256m-against-384m) |
| `SONARLESS_INSTANCE` | `sonarless` | names the containers (`-server`, `-mcp`), network and volumes |
| `SONARLESS_AUTO_UPDATE` | `true` | daily background upgrade to a signed release once it is a day old, plus the MCP image ([Upgrading](upgrading.md)) |
| `SONARLESS_UPDATE_NOTICE` | `true` | in a terminal, a one-line stderr notice when a newer release exists |
| `SONARLESS_MCP_AGENT_TOOLS` | `true` | expose the `sonarless_*` tools to agents |
| `SONARLESS_PLUGINS_DIR` | `<config dir>/plugins` | extra plugin jars (a `shellcheck` binary there is mounted into CLI scans) |

Per project (also in `.sonarless.env`):

| Setting | Default | |
|---|---|---|
| `SONARLESS_PROJECT_KEY` / `SONARLESS_PROJECT_NAME` | detected | override the [detected](scanning.md#project-key-detection) key and name |
| `SONARLESS_SCANNER` | auto | `cli`, `maven`, `gradle` or `dotnet` |
| `SONARLESS_SCAN_TESTS` | `false` | run tests in build-based scans (needed for coverage) |
| `SONARLESS_FAIL_ON_GATE` | `false` | `sonarless-mcp scan` exits 2 when the quality gate fails, like `--fail-on-gate` ([exit status](scanning.md#exit-status)) |
| `SONARLESS_SOURCES` | `.` | `sonar.sources` for CLI scans without `sonar-project.properties` |
| `SONARLESS_SCANNER_IMAGE` | `sonarsource/sonar-scanner-cli:12.5` | sonar-scanner CLI image |
| `SONARLESS_METRICS_FILE` | `sonar-metrics.json` | file `sonarless-mcp results` writes |

Read from the environment only:

| Variable | |
|---|---|
| `SONARLESS_HOME` | keep the config in this dir and the cache in its `cache/` subdir instead of the OS dirs (tests, a second install) |
| `SONARLESS_MCP_TOKEN` | the gateway token, for Grok Build (Cursor), VS Code and Codex ([AI clients](clients.md#gateway-token-and-autostart)) |
| `SONARLESS_REMOTE_TOKEN` | token for `remote add` / `remote update` instead of the prompt |
| `SONARLESS_GATEWAY_SUPERVISED` | set by the login service; not for you to set |
| `GH_TOKEN`, `GITHUB_TOKEN` | GitHub token for release checks and `upgrade`, so GitHub's API rate limit doesn't block them ([Upgrading](upgrading.md#github-rate-limits)) |

The installer has its own variables; see [Install](install.md#installer-options).

### MCP toolsets

Every tool the MCP server lists costs agent context on each session. The
default is the SonarQube MCP server's own default without `dependency-risks`:
its one tool, `search_dependency_risks`, needs SonarQube's software composition
analysis (Enterprise), so on the local Community server it can only fail. That
drops about 7% of the tool list (1.4 of 21.7 KB with one remote, MCP server
1.33); every tool the skill and these docs name stays.

- `SONARLESS_MCP_TOOLSETS=default` leaves the choice to the MCP server again
  (`dependency-risks` comes back), for a remote with Advanced Security. Only
  the `java` engine has that tool, so with the engine left at its default
  this setting uses `java`.
- To add other toolsets, list them: for example
  `coverage,duplications,issues,measures,projects,quality-gates,rules,security-hotspots,dependency-risks,sources,languages,system,webhooks,portfolios`
  also enables the server's opt-in Server toolsets. The names are the
  server's `SONARQUBE_TOOLSETS`; an unknown name is ignored and `projects` is
  always on. A toolset outside the default ones has no native tools, so with
  the engine left at its default, listing one uses `java`
  ([MCP engine](#mcp-engine)).

The setting applies to the local and every remote server, with either engine;
with `java`, changing it recreates the MCP containers on next use.

### MCP engine

By default (`SONARLESS_MCP_ENGINE=native`) sonarless-mcp answers the SonarQube
MCP tools itself, in the stdio bridge and the gateway, by calling the
SonarQube Web API with the shared token. No MCP container is created, started
or pulled (locally or for remotes), and there is no class-data archive: the
first tool call is answered in about 35 ms from process start instead of 3 to
8 s, and the ~180 MiB of the MCP container are gone
([measured](performance.md#native-mcp-engine)).
`SONARLESS_MCP_ENGINE=java` runs SonarSource's sonarqube-mcp server instead, a
Java program in the shared MCP container.

- **The same tools.** It serves the 17 tools of the default toolsets of
  sonarqube-mcp 1.35 with their exact names, descriptions and input schemas,
  and mirrors each tool's output and error messages, including the
  input-validation errors. A live comparison of all 17 tools (36 calls) gave
  byte-identical results except the SonarQube URL inside an error message:
  the host URL (`http://localhost:9234/...`) instead of the container-network
  one.
- **Only those tools.** `SONARLESS_MCP_TOOLSETS` and `SONARLESS_MCP_READ_ONLY`
  filter them as they do the Java server (`projects` is always on); a toolset
  outside the default ones (`dependency-risks`, `sources`, `languages`,
  `system`, `webhooks`, `portfolios`) has no native tools. With the engine
  left at its default, asking for one (or for `default`, which brings
  `dependency-risks` back) uses `java`, and `status` and `doctor` say why;
  with `SONARLESS_MCP_ENGINE=native` set, those toolsets are left out and
  sonarless-mcp says so on stderr.
- **Remotes too.** With `native`, remote servers are queried directly from
  sonarless-mcp as well; they need no MCP container or port.
- `sonarless-mcp status` shows which engine is in use (`doctor` too). Switching takes effect
  for new bridge sessions and after a gateway restart (`sonarless-mcp stop --all`,
  then the next client starts it); a leftover MCP container is stopped by
  `stop` or the idle stop.

Security hotspots depend on the SonarQube you run. SonarQube Server from 2026.5
and Community Build from 26.8 turn them into issues, and there the three
hotspot tools say so and point to `search_sonar_issues_in_projects`. On an older
version (`SONARLESS_SONARQUBE_VERSION`, or a remote's own) they work as before.
The engine asks each server for its version, again after a minute, and never
changes your setting. The tool descriptions follow the local server; with
remotes they say so, and each answer follows the server it came from.

#### Java and native at a glance

Measured on the same machine and project; method in
[Performance](performance.md#native-mcp-engine).

| | `java` | `native` (default) | Difference |
|---|---|---|---|
| First tool call, MCP container stopped (the usual state after the idle stop) | 5.5 s median (2.9 to 8.4 s) | 0.035 s median (0.031 to 0.042 s) | about 157x faster |
| `initialize` answered | 3.0 s | 0.022 s | about 136x faster |
| First tool call, container already running | 0.06 s | 0.035 s | about 1.7x faster |
| 36-call agent session, total | 1.43 s | 1.33 s | about the same (SonarQube does the work) |
| Extra RAM for the MCP tools | 178 MiB (MCP container) | 0 (inside the bridge or gateway both engines run) | 178 MiB less |
| Download | 572 MB `sonarqube-mcp` image | none | 572 MB less |
| Class-data archive build (AppCDS) | yes, in the background after a start | not needed | none |
| Tools | every toolset of sonarqube-mcp | the 17 tools of the default toolsets | non-default toolsets need `java` |
| Output | sonarqube-mcp itself | the same: `tools/list` identical, 30 of 36 results byte-identical in a live comparison (the rest: the SonarQube URL in error texts, and data that changed between runs) | |

#### Choosing the engine

- **`native` is the default**, unless `SONARLESS_MCP_TOOLSETS` asks for a
  toolset only `java` serves (above).
- **`java` stays available.** `sonarless-mcp config set SONARLESS_MCP_ENGINE java`
  keeps the sonarqube-mcp container: for the toolsets the native engine
  doesn't cover, for tools a newer sonarqube-mcp image adds before the native
  engine has them (it mirrors sonarqube-mcp 1.35), or to rule the engine out
  when something looks wrong. The class-data archive and the MCP image pull
  only happen with `java`.

### MCP class-data archive (AppCDS)

The MCP server is a Java program that loads about 12,000 classes at every
start. With `SONARLESS_MCP_APPCDS=true` (the default) sonarless-mcp keeps those
classes in a class-data archive the JVM maps instead of loading them again:
the server answers in about 2 s instead of 3.5 to 4, and uses about 30 MiB less
memory ([measured](performance.md#appcds-for-the-mcp-jvm)).

- **A start never waits for it.** Without a finished archive for the current
  MCP image and `SONARLESS_MCP_JAVA_OPTS`, the MCP container starts as before;
  once it answers, a one-off container `<instance>-cds` builds the archive in
  the background (about 10 s: a training start of the MCP server, then the
  dump). The next start of the MCP container (after the idle stop, `stop`, or
  an image update) uses it. A running container is never restarted for it.
- **One archive, the current one.** It lives in the Docker volume
  `<instance>-cds` (about 100 MiB), mounted read-only into the MCP containers.
  A new MCP image or new JVM options get a new archive; the build removes the
  old one.
- **Never a failed start.** The JVM checks the archive before it maps it
  (`-Xshare:auto -XX:+VerifySharedSpaces`) and runs without it when it does not
  fit or is damaged. A failed build or a rejected archive is recorded and tried
  again after a day, or at once for a new image or new JVM options.
- **The training start needs the local SonarQube**, as every MCP start does
  (the server checks it before it answers); the build only runs right after
  the MCP server got ready.
- **`used` is checked, not assumed.** After a start with the archive,
  sonarless-mcp reads the JVM's log for a rejection and then looks in
  `/proc/<pid>/maps` inside the container for the mapped file. An archive the
  JVM rejected or did not map (a missing file, say) is recorded as failed with
  the reason, and the next start runs plain. Only the local MCP container is
  checked and recorded: remote MCP containers map a ready archive the same way
  (read-only, `-Xshare:auto`) but never change its state.
- **`status` and `sonarless-mcp appcds` show the state**: `none` (built after
  the next start), `building`, `ready` (used from the next start), `used`,
  `failed` (with the reason and when it is tried again) or `disabled`. The
  last build's outcome is `<cache dir>/<instance>-cds.json`.

```sh
sonarless-mcp appcds                   # the archive's state
sonarless-mcp appcds rebuild           # build it again now (starts SonarQube if needed), wait for it
sonarless-mcp appcds rebuild --no-wait # start the build and return
```

`appcds rebuild` retries at once what a start would leave for a day (a failed
build, a rejected archive). The MCP server uses the new archive from its next
start: `sonarless-mcp stop` or the idle stop.

The archive is for the `java` engine only: the native engine (the default)
runs no JVM and uses no archive. `SONARLESS_MCP_APPCDS=false` recreates the MCP containers without the archive
on next use and builds none; `docker volume rm <instance>-cds` frees its disk
space.

### SonarQube AOT caches

SonarQube's web server loads, links and compiles its classes anew at every
start. With `SONARLESS_SERVER_AOT=true` (the default) its JVM and the compute
engine's start from a JDK AOT cache (JDK 25, the SonarQube image's Java) holding those
classes already loaded and linked: on the measured machine a restart after an
idle stop was ready in 19 s instead of 30, and the web server used about
20 MiB less memory ([measured](performance.md#sonarqube-restart-jdk-aot-cache)).

- **Written on the way down.** A server start without a cache runs both JVMs
  in training mode; each writes its cache as it exits, when the server stops
  (the idle stop, `sonarless-mcp stop`). That stop takes about 30 s instead of
  a few; the container gets a 120 s stop grace period for it. The next start
  maps the caches. Nothing ever waits for them, and the container is not
  recreated for them.
- **Elasticsearch has none.** It patches the JDK's `java.base` module, which
  turns class-data sharing off for its JVM.
- **In the server's data volume**, `/opt/sonarqube/data/sonarless-aot`
  (about 250 MiB for the two), named after the image and the web and compute
  engine options. A new image (a new SonarQube version gets its own volume
  anyway) or a new heap setting trains new caches; the old ones are removed
  at the next start.
- **Never a failed start.** The JVM checks a cache against itself (JDK,
  options, class path, jar times) and its checksum (`-XX:+VerifySharedSpaces`)
  and runs without it when it does not fit. After each start sonarless-mcp
  checks in `/proc/<pid>/maps` that the web server mapped its cache; a cache it
  did not map is removed and trained again at the next stop, and a second
  rejection in a row turns the caches off for a day.
- **`status`** shows `training` (written at the next stop), `used`, `off`
  (rejected twice; with the time it is tried again) or `disabled`.

`SONARLESS_SERVER_AOT=false` recreates the server container on next use
without them (its data kept); the cache files stay in the data volume until
`sonarless-mcp reset`.

## Files

| | Linux | macOS | Windows |
|---|---|---|---|
| config dir | `~/.config/sonarless-mcp` (`$XDG_CONFIG_HOME`) | `~/Library/Application Support/sonarless-mcp` | `%AppData%\sonarless-mcp` |
| cache dir | `~/.cache/sonarless-mcp` (`$XDG_CACHE_HOME`) | `~/Library/Caches/sonarless-mcp` | `%LocalAppData%\sonarless-mcp` |

With `SONARLESS_HOME` set, the config dir is that directory and the cache dir
its `cache` subdirectory.

In the config dir: `config.env`, `mcp-gateway-token` (owner-only),
`remotes.json` and `remotes/<name>.token`, `skills.json` (the
[skill copies](clients.md#agent-skill)), and `plugins/`.

In the cache dir: logs (`gateway.log`, `update.log`, `release-check.log`,
`watcher.log`),
`gateway.pid`, `update-state.json`, the Sigstore root cache `sigstore-tuf-rs/`,
locks, the MCP tool cache, `<instance>-cds.json` (the last
[class-data archive](#mcp-class-data-archive-appcds) build) and `scanner/`,
the sonar-scanner container's cache (the analyzers and JRE it fetches from the
server, about 300 MB; safe to delete, the next scan fetches them again).

Scan history lives in Docker volumes named after `SONARLESS_INSTANCE`, one set
per SonarQube version. The MCP class-data archive lives in the volume
`<instance>-cds`.

## SonarQube versions

SonarQube's embedded database cannot be upgraded across versions, so each
version keeps its own data volumes: a new `SONARLESS_SONARQUBE_VERSION` starts
with fresh history, and switching back restores the old one.
`sonarless-mcp reset --yes` wipes the current version's history.
