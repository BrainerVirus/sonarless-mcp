# Experiment: the native MCP engine in Blood and Rust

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

Linux 6.8, 14 cores, Blood 0.0.19 with Clang 18, Rust 1.96.1, Go 1.27.5,
2026-12-24. All three have the same scope: Go is `bench/goslice` (the real
engine and nothing else), Rust is [`../rust`](../rust). They talk to
`bench/fakesonar`, which answers at once. Median (min to max) of 9 alternating
runs; each run makes 2,000 small calls and 300 calls that return 500 issues
(449 KiB from SonarQube).

| | Go | Blood | Rust |
|---|---|---|---|
| Binary, stripped | 6.58 MiB | 2.19 MiB | 4.52 MiB |
| Start to `initialize` answered | 1.91 ms (1.73 to 3.34) | 1.08 ms (0.92 to 1.36) | 1.41 ms (1.06 to 1.92) |
| Small call | 0.109 ms (0.107 to 0.239) | 0.071 ms (0.070 to 0.168) | 0.060 ms (0.059 to 0.082) |
| 500-issue call | 5.70 ms (5.62 to 13.6) | 2.34 ms (2.21 to 6.26) | 1.68 ms (1.61 to 3.39) |
| CPU per 500-issue call | 6.57 ms | 2.37 ms | 1.67 ms |
| RSS after the first call | 7.30 MiB | 3.64 MiB | 3.73 MiB |
| RSS after the session | 13.2 MiB (13 to 13.8) | 7.80 MiB (7.65 to 8.26) | 4.57 MiB (4.55 to 4.66) |
| Nine idle copies, all together | 16.6 MiB | 4.2 MiB | 4.3 MiB |

The Go and Rust engines decode into typed structs; the Blood one builds a
generic JSON tree first, so part of its gap to Rust is this port, not the
language. `GOGC=20` brings Go's RSS after the session down to 11.3 MiB, for 39%
more CPU on the 500-issue call.

For scale: SonarQube itself takes about 2 GiB. Nine idle bridges of the released
Go sonarless-mcp 0.24.1, one per opencode session on the same machine, take 49
MiB together (4.5 MiB private each). A Go bridge that starts one of these
engines as a child would use more memory, not less: the gain needs the
long-lived process itself to be the small one.

## Parity

`bench/parity.py 40` sends the same calls to both engines and compares the
answers and the requests SonarQube gets, with Go as the reference: 1,227
comparisons, 0 differences in well-formed answers. In 83 of the randomly
corrupted ones only one engine refuses the answer: Go checks every field it
declares, Blood the ones it reads. Rust has 0 differences too, and 31 of those
corrupted answers. Connection errors carry other words in each.

## What blocks a full port to Blood

- **TLS.** Blood's own documentation calls its TLS and cryptography unaudited
  and not for production. Remote servers over https and release downloads need
  them.
  It is TLS 1.3 only: tried without a token on 2026-12-24, sonarcloud.io gave
  all three engines the same answer, while the handshake with
  next.sonarqube.com failed in Blood and worked in Go and Rust.
- **Signed upgrades.** Blood has no Sigstore library, so the verifier would stay
  a Go helper.
- **Platforms.** 0.0.19 ships for Linux (glibc; x86-64 needs AVX2) and Apple
  Silicon. Windows is experimental and an Intel Mac is a cross-compilation
  target only; from Linux, builds for arm64, macOS and Windows stop at the link
  step without each platform's SDK. sonarless-mcp ships for Linux, macOS and Windows on amd64 and
  arm64.
- **Network.** The HTTP client dials IPv4 only.
- **Stability.** No compatibility before 1.0, and the ownership checker has
  known gaps.

## Run it

Needs Blood 0.0.19, Clang 16 or newer, and Rust.

```sh
export BENCH_BIN=/tmp/opencode/blood-bench && mkdir -p "$BENCH_BIN"
CGO_ENABLED=0 go build -trimpath -ldflags='-s -w' -o "$BENCH_BIN/" ./blood/bench/goslice ./blood/bench/fakesonar
cd blood
blood build sonarless.main -o "$BENCH_BIN/bloodslice"
(cd ../rust && cargo build --release && cp target/release/rustslice "$BENCH_BIN/")
python3 bench/parity.py 40 bloodslice
python3 bench/parity.py 40 rustslice
python3 bench/bench.py 9
```

`gen_data.py` rewrites `data.blood` from the Go engine's `tools.json` and
instructions.
