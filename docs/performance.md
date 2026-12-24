# Performance

Measurements behind the memory defaults, with the method so they can be
repeated. All runs used a throwaway instance (`SONARLESS_INSTANCE=perftest`,
its own `SONARLESS_HOME` and ports), never a real install. The scripts are in
[`scripts/perf/`](../scripts/perf).

Measured on 2026-11-25: Linux 6.8, 14 cores, 31 GiB RAM, Docker 29.10, SonarQube
`26.6.0.123539-community` (Java 25), `sonarsource/sonarqube-mcp:latest` built
2026-11-20 (a jlinked Java 21.0.13), sonar-scanner-cli 12.4.

## Summary

| Question | Result | Default |
|---|---|---|
| Is a 256m Elasticsearch heap enough for a large repo? | Yes. No OutOfMemoryError, no full GC, live old generation at most 72 MiB; same compute-engine time as 384m | `SONARLESS_SEARCH_HEAP=256m` kept |
| Where does the MCP JVM's memory outside the heap go? | Class metadata (71 MiB) and symbols (34 MiB) for 14.5k loaded classes; code cache 13 MiB; 82 threads 8 MiB | `SONARLESS_MCP_JAVA_OPTS` kept |
| What does the native MCP engine save? | First tool call 35 ms after process start instead of 5.5 s (median, MCP container stopped); no MCP container (178 MiB) and no 572 MB image; no extra process (the bridge itself: [Go against Rust](#go-against-rust)) | `SONARLESS_MCP_ENGINE=native` is the default, `java` stays selectable; see [Native MCP engine](#native-mcp-engine) |
| Does a JDK AOT cache speed up a SonarQube restart? | Yes: ready in 19.4 s instead of 30.2 s (median of 4 restarts each, alternating), web server RSS 22 MiB lower; only the web server and compute engine can use one | `SONARLESS_SERVER_AOT=true`: each JVM writes its cache when the server stops, the next start maps it; see [AOT cache](#sonarqube-restart-jdk-aot-cache) |
| Can SonarQube's JVMs use less memory under a scan? | Candidates save about 370 MiB at the peak (launcher -86 MiB, compute engine -221 MiB), but one run each showed a slower compute engine (16.4 s against 13.4 s) and the launcher's old generation near its cap | Nothing shipped; see [Server memory](#sonarqube-server-memory) |
| What did moving from Go to Rust save? | Nine open clients' stdio bridges: 11.2 MiB instead of 34.8 MiB together; the gateway 6.6 MiB instead of 12.4 | Rust since v0.25; see [Go against Rust](#go-against-rust) |
| Does AppCDS help the MCP JVM? | Yes: ready in 2.1 s instead of 3.9 s, java RSS 25 to 30 MiB lower, with the archive sonarless-mcp builds itself | `SONARLESS_MCP_APPCDS=true`: built in the background, used from the next start; see [AppCDS](#appcds-for-the-mcp-jvm) |

## Elasticsearch heap: 256m against 384m

**Method.** Scan a copy of the largest local repo the scanner actually
analyses (Workit at `bc1d174b`: 1508 files indexed, 972 analysed, 251,450 lines
of code, 3363 issues), once on a fresh server and again as a re-analysis, at
each heap. During each scan `jstat -gc` samples the Elasticsearch JVM every
second and `docker stats` samples the server container. After the scans, a
burst of 60 issue searches with facets (the queries the MCP issue tools send)
runs against the same index. The OutOfMemoryError, GC-overhead and
circuit-breaker counts come from `es.log`, `ce.log` and `web.log`.

| Run | Scan wall | Scanner total | Compute engine | Young GCs | Full GCs | Heap used, peak | Old gen, peak | Server container, peak |
|---|---|---|---|---|---|---|---|---|
| 256m, fresh | 190.8 s | 2:46 | 21.8 s | +1 (5 ms) | 0 | 164 MiB | 72 MiB | 2446 MiB |
| 256m, re-analysis | 174.9 s | 2:42 | 10.6 s | +1 (4 ms) | 0 | 196 MiB | 72 MiB | 2623 MiB |
| 256m, re-analysis after a recreate | 163.8 s | 2:26 | 15.4 s | +1 (6 ms) | 0 | 185 MiB | 42 MiB | 1989 MiB |
| 384m, fresh | 172.7 s | 2:30 | 20.9 s | +1 (4 ms) | 0 | 293 MiB | 120 MiB | 2494 MiB |
| 384m, re-analysis | 156.3 s | 2:23 | 11.1 s | 0 | 0 | 230 MiB | 120 MiB | 2659 MiB |
| 256m, 60 issue searches | 16.4 s | | | +2 (7 ms) | 0 | 211 MiB | 72 MiB | |
| 384m, 60 issue searches | 15.7 s | | | +2 (6 ms) | 0 | 322 MiB | 120 MiB | |

No run logged an OutOfMemoryError, a GC-overhead error or a tripped circuit
breaker. Elasticsearch spent under 40 ms in GC across a whole scan at either
size. The difference in wall time sits in the scanner's JavaScript/TypeScript
sensor (149, 147 and 129 s at 256m; 135 and 130 s at 384m), which runs in the
scanner container and never calls Elasticsearch: the third 256m run was as
fast as the 384m runs. The work Elasticsearch takes part in, the compute engine,
took the same time at both sizes. A larger heap only lets G1 leave more
garbage before it collects, which is why the peaks rise with the heap.

Elasticsearch's memory outside the heap (class metadata, code, threads) was
142 to 158 MiB at both sizes, and it maps index files outside the heap through
the page cache, so the heap is not its whole footprint.

## MCP JVM native memory

**Method.** `scripts/perf/mcp-nmt.sh` runs the MCP container with the default
`SONARLESS_MCP_JAVA_OPTS` plus `-XX:NativeMemoryTracking=summary`, runs an
agent-like session (initialize, `tools/list`, 12 tool calls: projects, quality
gate, measures, six pages of issues, three rules), then reads
`VM.native_memory summary`. The image ships only `java`, so `jcmd` runs from a
JDK 21 container that shares the MCP container's PID namespace and user
(`--pid container:<mcp> --user 100:101`).

| Area (committed) | Default | With AppCDS |
|---|---|---|
| Java heap | 64.0 MiB | 64.0 MiB |
| Metaspace (non-class metadata) | 71.0 MiB | 4.1 MiB |
| Symbol | 34.3 MiB | 2.3 MiB |
| Code (C1 only) | 13.2 MiB | 11.8 MiB |
| Class space and class malloc | 11.2 MiB | 2.7 MiB |
| Thread (82 threads, 512k stacks) | 8.2 MiB | 8.0 MiB |
| Shared class space (the mapped archive) | | 99.0 MiB |
| Internal, GC, compiler, other | 2.4 MiB | 2.4 MiB |
| NMT's own bookkeeping | 4.5 MiB | 1.4 MiB |
| Total committed | 209.2 MiB | 196.3 MiB |

At the moment of the read the JVM had 14,507 classes loaded (13,474 instance
classes and 1,033 array classes, NMT's count). They cost more than the heap:
metadata and symbols together are 105 MiB.

`MaxMetaspaceSize=128m` caps class metadata and class space together. The
table shows committed memory; NMT also reports what is used inside it:
metadata used 70.0 MiB (70.6 MiB committed; the table's 71.0 MiB adds the
category's own malloc) plus class space used 9.2 MiB (9.8 MiB committed) make
the 79 MiB of the cap in use. The cap only limits growth, so lowering it frees
nothing and only brings an OutOfMemoryError in Metaspace closer. The
thread count comes from the server's own pools, not from a JVM option.

Apart from AppCDS, no option to shrink metadata or symbols was measured. The
size follows the number of classes the server loads, and AppCDS is the one
change measured that moves both out of committed native memory: into a
read-only mapped file, of which only the pages touched are resident.

## AppCDS for the MCP JVM

**Method.** The image's jlinked JDK has no base CDS archive, so
`-XX:+AutoCreateSharedArchive` only warns
(`ArchiveClassesAtExit is unsupported when base CDS archive is not loaded`).
A static archive works (`scripts/perf/mcp-cds.sh`): a training run with
`-XX:DumpLoadedClassList` and the agent session writes a class list of 12,965
lines (the classes the JVM may archive, lambda entries included, recorded up
to the training run's exit), then `java -Xshare:dump` with the same options
writes a 101 MiB archive in about 5 s. In a run with the archive,
`-Xlog:class+load` logged 13,299 instance classes loaded up to the container's
stop, 12,443 of them from the archive. The three counts differ because each
is taken at a different point and counts different things: the list leaves
out classes the JVM cannot archive, the log counts instance classes only, and
NMT's 14,507 includes array classes. Each run starts a fresh container and measures
`docker run` to `/health` answering 200, then the java RSS (`VmRSS`) and the
container's memory (`docker stats`) 10 s after ready and after the agent
session.

| | Ready (median) | Java RSS idle | Java RSS after session | Container after session |
|---|---|---|---|---|
| Default options, 7 runs | 4.1 s (3.8 to 7.5) | 219 MiB | 231 MiB | 207 MiB |
| Default options + AppCDS, 6 runs | 2.0 s (1.4 to 2.5) | 191 MiB | 201 MiB | 171 MiB |

Tool latency did not change (every session's 12 calls finished in under 2 s).

With a stale archive (`scripts/perf/mcp-stale.sh`: the same jar with another
timestamp mounted over it) the JVM logs `[cds] ... timestamp has changed`, runs
without the archive and lands on the default numbers (ready 3.3 s, RSS
218 MiB), so a stale archive costs startup time, not correctness.

### As shipped

sonarless-mcp builds and uses the archive on its own
(`SONARLESS_MCP_APPCDS`, [Configuration](configuration.md#mcp-class-data-archive-appcds)).
The design follows from the measurements above and the ones below:

- **Never block a start.** The archive needs a training start and a dump
  (7 to 12 s on this machine), so the MCP container starts without one and a
  one-off container, `<instance>-cds`, builds it once the server answers. Its
  fixed name is the lock: a second process that tries to start a build gets
  Docker's name conflict and leaves it to the first. The next start of the MCP
  container uses the archive; a running container is never recreated for it.
- **What the training run loads.** The build starts the MCP server with
  `-XX:DumpLoadedClassList`, waits for `/health`, sends one `initialize`
  without a token (the request path up to the 401), and stops it. It never
  holds a SonarQube token, so it runs no agent session: that list has about
  12,000 classes against 12,965 for the session-trained one above, and costs
  about 5 MiB of java RSS after a session (205 against 201 MiB), nothing in
  ready time.
- **No SonarQube, no archive.** The MCP server does not answer `/health`
  without a reachable SonarQube (measured: no answer after 30 s, with a
  connection error to the configured URL), so a training start without one
  lists only the classes of a failed start. There is no fallback class list:
  the build only starts right after the MCP server got ready, and a training
  start that never answers fails the build, which is recorded and tried again
  after a day.
- **Keyed by image ID and JVM options.** The archive is named
  `<image ID, 12 hex>-<hash of SONARLESS_MCP_JAVA_OPTS>.jsa`, and the dump runs
  with exactly the options of the runs that map it. A new image or new options
  get a new archive; a successful build deletes every other one.
- **Atomic publish.** The dump writes a temporary file, a test run maps it
  with `-Xshare:on`, and only then is it renamed into place. A failed dump
  (a full disk, say) removes the temporary file and keeps the previous
  archive.
- **Fail open.** Runs use `-Xshare:auto`, never `on`: whatever is wrong with
  the archive, the JVM starts without it. sonarless-mcp reads the container's
  log from that start on, and a `[warning][cds]` line (the JVM's reason for
  not mapping the archive) records the archive as failed: the next start runs
  plain, and `status` shows the reason. A failed build or a rejected archive
  is tried again after a day, or at once for a new image or options.
- **A named volume**, `<instance>-cds`, mounted read-only into the MCP
  containers: not a bind mount, so it behaves the same on Docker Desktop and
  with Windows paths. The build container mounts it at the image's own
  `/app/storage`, so Docker gives the fresh volume that directory's owner and
  the image's user (appuser, 100:101) writes the archive without a root step.

**What the JVM does with a bad archive** (`-Xshare:auto`, the
`sonarsource/sonarqube-mcp` JDK 21.0.13, `java -version` with the archive):

| Archive | Without `-XX:+VerifySharedSpaces` | With it |
|---|---|---|
| Missing file | runs without it, logs nothing | the same |
| Truncated | `[warning][cds] The shared archive file has been truncated.`, runs without it | the same |
| First 4 bytes overwritten | `[warning][cds] The shared archive file has a bad magic number`, runs without it | the same |
| 4 bytes overwritten in the middle | **maps it** (says `sharing`) | `[warning][cds] Checksum verification failed.`, runs without it |
| Jar changed (another timestamp) | `[warning][cds] ... timestamp has changed.`, runs without it | the same |

Without the checksum a damaged archive is mapped as if it were whole.
`-XX:+VerifySharedSpaces` costs about 60 ms per JVM start (`java -version`
with the archive, 10 rounds of 5 runs: 76 to 86 ms without, 129 to 152 ms
with), against the 1.5 to 2 s the archive saves, so sonarless-mcp turns it on.
A missing file is the one case the JVM does not report. So after every start
with the archive sonarless-mcp also checks that the JVM mapped it: one
`docker exec <instance>-mcp sh -c 'grep -l -F /cds/<key>.jsa /proc/[0-9]*/maps'`
(busybox sh and grep are in the image; without them it reads the init's
`/proc/1/task/1/children` and the JVM's `/proc/<pid>/maps` with `cat`). Only a
start seen mapping the archive is reported as `used`; one that did not map it
records the archive as failed. A removed volume is caught earlier: the start
checks that the volume exists before it mounts it, and builds again when not.

**Shipped numbers.** The archive the `<instance>-cds` container built
(11,698 classes, 95 MiB), run the way the MCP container runs it
(`-XX:SharedArchiveFile=... -Xshare:auto -XX:+VerifySharedSpaces`, the volume
mounted read-only), against the default options, alternating, 6 runs each with
`scripts/perf/mcp-run.sh`:

| | Ready (median) | Java RSS idle | Java RSS after session | Container after session |
|---|---|---|---|---|
| Default options, 6 runs | 3.9 s (3.4 to 5.7) | 219 MiB | 230 MiB | 206 MiB |
| Default options + the built archive, 6 runs | 2.1 s (1.7 to 2.4) | 189 MiB | 205 MiB | 171 MiB |

One archive run reported 247 MiB for the container after the session (the
other five 171 to 172 MiB) with the same java RSS; the page cache Docker
charges to a container's memory includes the mapped archive's pages when the
container is the first to read them.

The live checks on the perftest instance, with the built binary: no archive
gave a plain start and a build in the background (7 s); after a stop the
container was recreated with the archive (`/proc/<java>/maps` showed it
mapped; `status`: `used`); 4 bytes overwritten in the archive gave
`Checksum verification failed` in the log, a plain start, `status`:
`failed`, and no rebuild on the following start; deleting the record file
rebuilt it; `SONARLESS_MCP_APPCDS=false` recreated the container without the
archive and started no build; another MCP image got its own key, a plain
start and its own build, which replaced the other image's archive. With the
mapping probe: a start with the archive recorded that start as mapped
(`appcds`: `used`); the archive file deleted from the volume (the volume
kept) gave `failed: the JVM did not map /cds/<key>.jsa`; `appcds rebuild`
built it again in about 10 s, and the next start was `used` again.

## Native MCP engine

The native engine is the default; `java` stays selectable
([choosing the engine](configuration.md#choosing-the-engine)). At a glance:

| Metric | `java` | `native` | Factor |
|---|---|---|---|
| First tool call, MCP container stopped | 5.5 s | 0.035 s | ~157x |
| `initialize` answered, container stopped | 3.0 s | 0.022 s | ~136x |
| First tool call, container running | 0.06 s | 0.035 s | ~1.7x |
| MCP tools' memory | 178 MiB (container) | 0 extra (answered inside the bridge or gateway) | 178 MiB less |
| Image to download | 572 MB | none | 572 MB less |
| 36-call session | 1.43 s | 1.33 s | ~1.1x |

The details and method follow.

Measured on 2026-12-10, same machine (Docker 29.10.1, Go 1.27.4), SonarQube
`26.6.0.123539-community`, `sonarsource/sonarqube-mcp:latest` = 1.34.0.5518
(AppCDS archive ready), on a throwaway instance (`SONARLESS_INSTANCE=nativecheck`,
its own `SONARLESS_HOME` and ports) with a small scanned Python project (3
files, issues, two Security Hotspots, a duplicated block, a generic coverage
report).

A Python driver starts `sonarless-mcp mcp <project>` with the engine set by
`SONARLESS_MCP_ENGINE`, sends `initialize`, then calls
`search_my_sonarqube_projects` until it succeeds. *First tool call* is the
time from starting the process to that first successful answer; the SonarQube
server is running, and for `java` the MCP container is stopped before each run
(`docker stop <instance>-mcp`), the usual state after the idle stop. Bridge RSS
is `VmRSS` of the `sonarless-mcp mcp` process; the container's memory is
`docker stats` after a session of 36 tool calls.

| | First tool call (5 runs) | `initialize` answered | Bridge RSS | MCP container | Image |
|---|---|---|---|---|---|
| `java`, container stopped | 5.5 s median (2.9 to 8.4) | 3.0 s (from the cache, after the 3 s cold-start wait) | 26 MiB | 178 MiB | 572 MB |
| `java`, container running | 0.06 s | 0.04 s | 28 MiB | 178 MiB | 572 MB |
| `native` | 0.035 s median (0.031 to 0.042) | 0.022 s | 25 MiB (28 MiB after the 36 calls) | none | none |

Tool latency is the same or lower: the 36 calls took 1.33 s in total with
`native` and 1.43 s with `java` (most of it SonarQube itself, e.g. the issue
transition). The bridge is the same Go process in both cases, so its RSS does
not change; the saving is the whole MCP container.

Parity, from the same session run against both engines: `tools/list` is
identical, and 30 of 36 tool results are byte-identical (text and
`isError`). The other six: four error messages name the SonarQube URL the
engine called (`http://localhost:19500/...` instead of the container-network
`http://nativecheck-server:9000/...`), and two Security Hotspot results
differ only in `updateDate`, because the previous run's status changes had
touched the hotspot. A run's write calls change what the next run reads, and
SonarQube orders metrics of equal sort key differently between requests, so
compare one engine's session against the other's, not against an older one.

## Go against Rust

Measured on 2026-12-24 on the same machine (load average 14): release builds of
v0.24.1 (Go 1.27.5) and of the Rust port, `native` engine, throwaway home, a
`docker` that always fails. Each bridge answered `initialize` and `tools/list`,
then sat idle for 8 s. PSS counts shared pages once across the processes.

| | Go | Rust |
|---|---|---|
| Nine idle bridges, PSS together | 34.8 MiB | 11.2 MiB |
| Private memory per bridge | 2.9 MiB | 0.6 MiB |
| Threads per bridge | 12 to 14 | 1 |
| Idle gateway, RSS | 12.4 MiB | 6.6 MiB |
| Bridge start to first `initialize` answer (median of 9) | 33 ms | 24 ms |
| `sonarless-mcp version` (median of 25) | 23 ms | 11 ms |

## SonarQube restart: JDK AOT cache

Measured on 2026-12-10, same machine (Linux 6.8, 14 cores, 31 GiB), SonarQube
`26.6.0.123539-community` (Temurin 25.0.3), with about 30 other containers
running on the machine, so the numbers move with its load; each comparison
below alternates the variants in one sitting.

**Where a restart goes.** The common start is a restart of an existing
container after the idle stop. SonarQube's launcher (a JVM) starts
Elasticsearch through its own launcher JVM, then the web server, then the
compute engine. `/api/system/status` says `UP` once the web server is up; the
compute engine comes up a few seconds later, off that path. From `sonar.log`
in a plain restart of 47 s: about 7 s until the Elasticsearch JVM runs, 19 s until it
is up, 21 s for the web server, then 9 s for the compute engine.

**Which JVMs can use a cache.** The image ships a full JDK 25 with its base
CDS archive, so JEP 483/514 AOT caches (`-XX:AOTCacheOutput` to train and
write in one run, `-XX:AOTCache` to use) work. Elasticsearch starts with
a patch-module option for java.base (its entitlement bridge jar), and a patched
`java.base` turns class-data sharing off: its JVM maps no archive at all
(`/proc/<pid>/maps` has no `.jsa`), and no option changes that. The web server
and compute engine take extra options through `SONAR_WEB_JAVAADDITIONALOPTS`
and `SONAR_CE_JAVAADDITIONALOPTS`.

**Training.** With `-XX:AOTCacheOutput=<file>` each JVM records what it loads
and writes the cache when it exits. SonarQube stops its processes gracefully
on `docker stop` (given time: Docker's default grace period is 10 s), so the
cache is written at the server's stop: the web server's took 12.6 s (172 to
174 MiB), the compute engine's 4.8 s (71 MiB), and the whole stop 34 s. A
training run served requests normally.

**Method.** `scripts/perf/server-boot.sh` recreates the perftest server
container the way sonarless-mcp does (same volumes, heaps and port) plus the
options under test, waits for `UP`, then stops and starts it N times, timing
`docker start` to `/api/system/status` `UP` (polled every 0.25 s), and 20 s
after each `UP` records the RSS of every JVM.

| Restarts | Ready, median (range) | Launcher | ES launcher | Elasticsearch | Web | Compute engine |
|---|---|---|---|---|---|---|
| Plain, 5 (busier machine) | 47.8 s (45.4 to 87.1) | 178 MiB | 108 MiB | 577 MiB | 506 MiB | 313 MiB |
| AOT caches, 5 (same hour) | 25.4 s (20.8 to 38.1) | 176 MiB | 110 MiB | 565 MiB | 482 MiB | 315 MiB |
| Plain, 4 | 30.2 s (27.9 to 37.5) | 178 MiB | 105 MiB | 570 MiB | 499 MiB | 317 MiB |
| AOT caches, 4 (right after) | 19.4 s (18.2 to 19.9) | 179 MiB | 107 MiB | 562 MiB | 476 MiB | 312 MiB |

With the cache the web server was up 8 s after its launch instead of 21 s,
and the compute engine 3 s after instead of 9. The ready time falls by a
third to a half, and the web server's RSS by 22 to 24 MiB (its metadata
comes from the mapped cache). The compute engine's RSS did not change.

**What the JVM does with a bad cache** (Temurin 25.0.3, a small program;
the default `-XX:AOTMode=auto`):

| Cache | Without `-XX:+VerifySharedSpaces` | With it |
|---|---|---|
| Missing file | runs without it, logs `[error][aot] Unable to map shared spaces` | the same |
| Truncated | `[warning][aot] The AOT cache has been truncated.`, runs without it | the same |
| 4 bytes overwritten in the middle | **maps it** | `[warning][aot] Checksum verification failed.`, runs without it |
| Other heap and GC options, or the jar touched | runs, silently | the same |

As with the MCP archive, only the checksum catches a damaged file, at about
40 ms per start on a 10 MiB cache.

### As shipped

`SONARLESS_SERVER_AOT` ([Configuration](configuration.md#sonarqube-aot-caches)).
It follows the MCP AppCDS design where it fits, and differs where SonarQube
differs:

- **No build container.** Training needs a running SonarQube, and a second
  one cannot share the data volume (H2 locks it). So the server trains itself:
  the container's entrypoint is a small bash wrapper around the image's own,
  which at every start passes `-XX:AOTCache=<file> -XX:+VerifySharedSpaces`
  for a cache on disk and `-XX:AOTCacheOutput=<file>` otherwise. The
  decision is made in the container at each start, so a cache never needs a
  recreated container, and a start never waits for one.
- **A 120 s stop grace period** (the container's Docker stop timeout), so
  the training JVMs finish writing at the stop.
- **Keyed by image ID and options**: the files are
  `<key>-web.aot` and `<key>-ce.aot`, the key a hash of the image ID and the
  `SONAR_*_JAVAOPTS` values; the wrapper deletes every other file in the
  directory, a killed training's `.config` file included.
- **In the data volume** (`/opt/sonarqube/data/sonarless-aot`): per SonarQube
  version, owned by the image's user, gone with `reset`.
- **`used` is checked.** After `UP`, one `docker exec` looks for the web cache
  in `/proc/*/maps`. A cache on disk that is not mapped is removed (the next
  stop trains again) and marked; a second rejection in a row writes
  `<key>.off`, which the wrapper honours for a day (both JVMs run plain).

The live checks on the perftest instance, with the built binary: a first start
recreated the container with the wrapper (`status`: `training`); the stop took
34 s and left the two caches; the next start mapped both
(`/proc/<pid>/maps` of the web and compute-engine JVMs; `status`: `used`);
4 bytes overwritten in the web cache gave `Checksum verification failed` in
the container log, a plain start, the caches removed and the rejection
marked (`status`: `training` again); `SONARLESS_SERVER_AOT=false` recreated
the container with the image's own entrypoint (`status`: `disabled`).

## SonarQube server memory

**Method.** `scripts/perf/server-mem.sh` samples the RSS of each SonarQube JVM
every 2 s, idle, through a re-analysis of the Workit copy (`b6948b8b`, scanned
once before as a warm-up) and through the 60 issue searches of
`es-burst.sh`, and counts OutOfMemoryError and GC-overhead lines in the logs.
The variant ran in a container recreated by `server-boot.sh` with the spec
label sonarless-mcp gave the plain one, so `scan` used it as it was. One run
each; the machine was shared with about 30 other containers.

The JVMs at the defaults (heaps 256m/384m/256m, `SONARLESS_SERVER_AOT=false`):
SonarQube's launcher runs with the JVM's defaults (`java -jar
lib/sonarqube.jar`: G1 and a heap of a quarter of the machine's memory), and
Elasticsearch's launcher stays up next to it with its own
`-Xms4m -Xmx64m -XX:+UseSerialGC`.

| JVM | Plain: after the warm-up scan | Plain: scan peak | Plain: burst peak | Lean: idle | Lean: scan peak | Lean: burst peak |
|---|---|---|---|---|---|---|
| Launcher | 177 MiB | 178 | 178 | 91 | 91 | 91 |
| Elasticsearch launcher | 108 | 108 | 108 | 109 | 109 | 109 |
| Elasticsearch | 606 | 629 | 732 | 582 | 590 | 704 |
| Web server | 696 | 704 | 722 | 449 | 637 | 688 |
| Compute engine | 522 | 660 | 660 | 256 | 439 | 439 |
| Sum | 2109 | 2279 | 2400 | 1487 | 1866 | 2026 |

| | Scan wall | Compute engine | 60 issue searches | OOM / GC overhead |
|---|---|---|---|---|
| Plain | 176.9 s | 13.4 s | 15.1 s | 0 |
| Lean | 188.9 s | 16.4 s | 17.4 s | 0 |

Lean is `-XX:+UseSerialGC` for the web server and compute engine (through
`SONAR_*_JAVAADDITIONALOPTS`, heaps unchanged) and the launcher started as
`java -Xms8m -Xmx32m -XX:+UseSerialGC -XX:TieredStopAtLevel=1 -jar
lib/sonarqube.jar` (the container's command).

**Conclusion: nothing shipped.**

- The launcher is the clearest saving (86 MiB, no work of its own in a scan),
  but at `-Xmx32m` its old generation held 19.9 of 20.1 MiB committed after
  the scan (no full GC yet), too close to ship; and setting its options means
  replacing the image's command with its own `java -jar lib/sonarqube.jar`
  line, which older SonarQube images (`SONARLESS_SONARQUBE_VERSION`) do not
  share. Worth a follow-up with 48m to 64m and several runs.
- Serial GC moved the compute engine's peak down by 221 MiB, but its report
  took 16.4 s against 13.4 s, and the burst 17.4 s against 15.1 s, in single
  runs on a busy machine. That is within the noise seen before (compute
  engine 10.6 to 15.4 s for the same scan at the same options) but not shown
  to be free; it needs alternating repeated runs before a default change.
- Not measured for lack of time: smaller heaps (web 192m, compute engine
  256m), a lower `MaxDirectMemorySize` for Elasticsearch, `-Xss` and
  `MaxMetaspaceSize`. As the MCP measurements showed, a metaspace cap frees
  nothing; the heap is not most of these JVMs' RSS (the web server sits near
  450 to 700 MiB with a 256m heap).

## Repeat the measurements

Sourcing `scripts/perf/env.sh` points `HOME`, the `XDG_*` dirs and every
`SONARLESS_*` setting of the current shell at `PERF_DIR`, so run everything in
a subshell. Each script also checks on its own that `SONARLESS_INSTANCE`
contains `perftest` and that `SONARLESS_HOME` is under `PERF_DIR`, and stops
before any docker call if not.

```sh
export PERF_DIR=$(mktemp -d)
cargo build --release --locked && cp target/release/sonarless-mcp "$PERF_DIR/"
mkdir "$PERF_DIR/repo"           # scans write .scannerwork: scan a copy
git -C <repo> archive HEAD | tar -x -C "$PERF_DIR/repo"
(
  . scripts/perf/env.sh          # perftest instance, ports 19233 to 19236
  sl start
  scripts/perf/es-scan.sh es256 "$PERF_DIR/repo"
  scripts/perf/es-burst.sh es256-burst <project key>
  SONARLESS_SEARCH_HEAP=384m sl start            # recreates the server, data kept
  SONARLESS_SEARCH_HEAP=384m scripts/perf/es-scan.sh es384 "$PERF_DIR/repo"
  opts='-Xmx64m -XX:+UseSerialGC -XX:TieredStopAtLevel=1 -XX:ReservedCodeCacheSize=32m -XX:MaxMetaspaceSize=128m -Xss512k'
  scripts/perf/mcp-run.sh base "$opts"
  scripts/perf/mcp-nmt.sh nmt "$opts"
  scripts/perf/mcp-cds.sh "$opts"
  scripts/perf/mcp-run.sh cds "$opts -XX:SharedArchiveFile=/cds/app.jsa" -v "$PERF_DIR/cds:/cds:ro"
  scripts/perf/mcp-nmt.sh nmt-cds "$opts -XX:SharedArchiveFile=/cds/app.jsa" -v "$PERF_DIR/cds:/cds:ro"
  scripts/perf/mcp-stale.sh "$opts"
  # As shipped: let sonarless-mcp build the archive (start the MCP once, wait
  # for perftest-cds to exit), then compare it with the default options.
  key=<the key in $SONARLESS_HOME/cache/perftest-cds.json>
  scripts/perf/mcp-run.sh plain "$opts"
  scripts/perf/mcp-run.sh appcds "$opts -XX:SharedArchiveFile=/cds/$key.jsa -Xshare:auto -XX:+VerifySharedSpaces" \
    --mount type=volume,src=perftest-cds,dst=/cds,readonly
  # SonarQube restarts: plain, then with caches trained by one run that wrote
  # them at its stop (-XX:AOTCacheOutput=/opt/sonarqube/data/aot/web.aot and
  # ce.aot through SONAR_*_JAVAADDITIONALOPTS, then docker stop -t 180).
  scripts/perf/server-boot.sh plain 4
  scripts/perf/server-boot.sh aot 4 \
    -e SONAR_WEB_JAVAADDITIONALOPTS=-XX:AOTCache=/opt/sonarqube/data/aot/web.aot \
    -e SONAR_CE_JAVAADDITIONALOPTS=-XX:AOTCache=/opt/sonarqube/data/aot/ce.aot
  # JVM memory under a scan: give the variant container the spec label of the
  # one sonarless-mcp made, so `scan` does not recreate it.
  spec=$(docker inspect perftest-server --format '{{index .Config.Labels "sonarless-mcp.spec"}}')
  scripts/perf/server-mem.sh base-mem "$PERF_DIR/repo" <project key>
  scripts/perf/server-boot.sh lean 1 --label sonarless-mcp.spec=$spec \
    -e SONAR_WEB_JAVAADDITIONALOPTS=-XX:+UseSerialGC -e SONAR_CE_JAVAADDITIONALOPTS=-XX:+UseSerialGC \
    -- /opt/java/openjdk/bin/java -Xms8m -Xmx32m -XX:+UseSerialGC -XX:TieredStopAtLevel=1 -jar lib/sonarqube.jar -Dsonar.log.console=true
  scripts/perf/server-mem.sh lean-mem "$PERF_DIR/repo" <project key>
)
```

Afterwards remove only the perftest resources: the containers `perftest-server`,
`perftest-mcp`, `perftest-mcpx` and `perftest-cds` (with `docker rm -fv`, which
also drops the server's anonymous `/opt/sonarqube/temp` volume), the network
`perftest` and the volumes `perftest-server-<version>-{data,extensions,logs}`
and `perftest-cds`.

## Scanner cache

**Method.** On an isolated instance (SonarQube 26.12.0.136340-community,
sonar-scanner-cli 12.5, a 13-file Go project), scan twice with the scanner
container's `SONAR_USER_HOME` inside the throwaway container (as before), then
run the same scanner container twice with `SONAR_USER_HOME` on a bind-mounted
directory.

| Run | Wall time | Scanner `Total time` | Downloaded |
|---|---|---|---|
| no cache, 1st scan | 33.2 s (incl. project creation) | 19.3 s | ~306 MB |
| no cache, 2nd scan | 24.0 s | 15.2 s | ~306 MB |
| cache, 1st run (fills it) | 21.5 s | 17.8 s | ~306 MB |
| cache, 2nd run | 13.7 s | 11.6 s | 0 |

The analysis itself took the same 8.9 to 9.9 s in every run; the saving is the
JRE provisioning and analyzer download the scanner did on each start. Shipped:
`scan` mounts `<cache dir>/scanner` as the scanner container's
`SONAR_USER_HOME`.

