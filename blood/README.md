# Experiment: the native MCP engine in Blood

[Blood](https://github.com/anomalyco/blood) is a systems language from the
OpenCode team, first released as a pre-alpha (0.0.19) on 2026-12-22. This
directory reimplements `internal/mcp/native` in it, to measure what
sonarless-mcp would gain. It is not built, shipped or used by sonarless-mcp.

**Ported:** the engine behind the MCP tools: all 17 tools, argument
validation, toolsets, read-only mode, `initialize` and `tools/list`, on stdin
and stdout. That is about 2,200 of the repository's 26,000 lines of Go.

**Not ported:** the shim (project defaults, remotes, token refresh, cache), the
gateway, Docker, scans, setup, status, doctor and self-upgrade. Requests are
answered one at a time; the real shim answers them concurrently.

## Results

Linux 6.8, 14 cores, Blood 0.0.19 with Clang 18, Go 1.27.5, 2026-12-24. The Go
side is `bench/goslice`: the real engine with the same scope and nothing else.
Both talk to `bench/fakesonar`, which answers at once. Median (min to max) of 9
alternating runs; each run makes 2,000 small calls and 300 calls that return
500 issues (449 KiB from SonarQube).

| | Go | Blood |
|---|---|---|
| Binary, stripped | 6.58 MiB | 2.19 MiB |
| Start to `initialize` answered | 2.1 ms (1.93 to 2.75) | 1.2 ms (1 to 1.51) |
| Small call | 0.123 ms (0.108 to 0.219) | 0.077 ms (0.071 to 0.128) |
| CPU per small call | 0.11 ms | 0.04 ms |
| 500-issue call | 6.0 ms (5.7 to 8.46) | 3.04 ms (2.4 to 5.57) |
| CPU per 500-issue call | 6.87 ms | 3.0 ms |
| RSS after the first call | 7.27 MiB | 3.56 MiB |
| RSS after the session | 13.4 MiB (12.7 to 13.8) | 7.79 MiB (7.52 to 8.15) |
| Threads | 14 | 1 |

`GOGC=20` brings Go's RSS after the session down to 11.3 MiB, for 43% more CPU
on the 500-issue call.

For scale, the whole Go binary is 11 MiB. Its bridge takes 11.7 MiB before it
reaches a SonarQube and 25 to 28 MiB in use
([docs/performance.md](../docs/performance.md#native-mcp-engine)). SonarQube
itself takes about 2 GiB.

## Parity

`bench/parity.py 40` sends the same calls to both engines and compares the
answers and the requests SonarQube gets, with Go as the reference: 1,227
comparisons, 0 differences in well-formed answers. In 83 of the randomly
corrupted ones only one engine refuses the answer: Go checks every field it
declares, Blood the ones it reads. Connection errors carry other words.

## What blocks a full port

- **TLS.** Blood's own documentation calls its TLS and cryptography unaudited
  and not for production. Remote servers over https and release downloads need
  them.
- **Signed upgrades.** Blood has no Sigstore library, so the verifier would stay
  a Go helper.
- **Platforms.** 0.0.19 ships for Linux (glibc; x86-64 needs AVX2) and Apple
  Silicon. Windows is experimental and an Intel Mac is a cross-compilation
  target only. sonarless-mcp ships for Linux, macOS and Windows on amd64 and
  arm64.
- **Network.** The HTTP client dials IPv4 only.
- **Stability.** No compatibility before 1.0, and the ownership checker has
  known gaps.

## Run it

Needs Blood 0.0.19 and Clang 16 or newer.

```sh
export BENCH_BIN=/tmp/opencode/blood-bench && mkdir -p "$BENCH_BIN"
CGO_ENABLED=0 go build -trimpath -ldflags='-s -w' -o "$BENCH_BIN/" ./blood/bench/goslice ./blood/bench/fakesonar
cd blood
blood build sonarless.main -o "$BENCH_BIN/bloodslice"
python3 bench/parity.py 40
python3 bench/bench.py 9
```

`gen_data.py` rewrites `data.blood` from the Go engine's `tools.json` and
instructions.
