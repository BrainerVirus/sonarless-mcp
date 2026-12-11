# Upgrading

```sh
sonarless-mcp upgrade                    # install the latest release now (alias: update)
sonarless-mcp upgrade --check            # print installed and latest; change nothing
sonarless-mcp upgrade --version v0.9.0   # install that release (also an older one)
sonarless-mcp version                    # version, commit, build date, Go, OS/CPU
sonarless-mcp version --json
```

`upgrade` downloads the release for your OS and CPU, checks the signature of
its `checksums.txt` and the archive's SHA-256 ([Release signing](#release-signing)),
runs the new binary's `version` as a smoke test, and only then replaces the
running binary atomically. Any failed check leaves the installed binary
untouched and exits 1.

With the `java` engine it also pulls the latest SonarQube MCP image (`SONARLESS_MCP_IMAGE`), which the
shared MCP container picks up the next time it starts from stopped, never in
the middle of a session. Then it has the new binary run `skill sync`, so the
[agent skill](clients.md#agent-skill) copies in your home directory take the
new version at once, and prints one line per copy (a downgrade leaves them
alone):

```text
Upgraded sonarless-mcp 0.16.0 to 0.17.0 (/home/me/.local/bin/sonarless-mcp); restart your AI clients to use it
updated    ~/.agents/skills/sonarless-mcp    0.17.0
updated    ~/.claude/skills/sonarless-mcp    0.17.0
```

An upgrade the new binary could not sync (one run by sonarless-mcp 0.9.0 or
older, which had no `skill sync`, or a binary replaced by hand) is caught on
the new binary's first run: any command except `skill`, `upgrade` and
`version` brings stale copies in your home directory up to date first,
silently. Restart your AI clients to use the new binary; the gateway restarts
itself when its binary changes.

A development build (`go install`, `go build`) never upgrades itself: it
carries no [verifier helper](#the-verifier-helper), so `upgrade` prints the
`go install` command on stdout instead, changes nothing and exits 1.

## Background upgrades

Installed release binaries keep themselves current. At most once a day, the
gateway, the stdio bridge, `start` and `scan` start a background
`upgrade` that installs a newer release once it has been published for a full
day, so a broken release can be pulled before it reaches you. The same run
pulls the MCP image. Its log is `<cache dir>/update.log`
([file locations](configuration.md#files)).

`SONARLESS_AUTO_UPDATE=false` turns background upgrades off; `upgrade` still
works.

## Update notice

In an interactive terminal, sonarless-mcp prints one line on stderr when a
newer release exists (at most once a day), and one after a background upgrade
installed one:

```text
A new release of sonarless-mcp is available: 0.9.0 → 0.10.0; run `sonarless-mcp upgrade` (https://github.com/BrainerVirus/sonarless-mcp/releases/tag/v0.10.0)
```

It shows only when both stdout and stderr are a terminal and never in CI, and
never for `mcp`, `serve`, `ensure`, `upgrade` or `--json` output, so agents, MCP clients
and scripts never see it. `SONARLESS_UPDATE_NOTICE=false` turns it off.

The notice never slows a command down. It asks GitHub for the latest release
at most once a day, while the command runs. When the command finishes before
the answer (GitHub slow or unreachable), it waits at most 5 ms more, then
records the check as the day's and hands it to a detached
`sonarless-mcp upgrade --refresh` (30 s at most; its log is
`<cache dir>/release-check.log`), which stores the answer for the next
command. Until then the last known release is used. The background upgrade
does its own release check and is not affected.

## GitHub rate limits

Release checks and `upgrade` read releases from GitHub's REST API. Without a
token it allows 60 requests an hour per IP address, shared by every tool on
the machine (and every machine behind the same NAT). sonarless-mcp sends a
token when it finds one, which raises the limit to 5,000 an hour:

1. `GH_TOKEN`, else `GITHUB_TOKEN`;
2. else the GitHub CLI's login (`gh auth token --hostname github.com`, given
   a second to answer, asked once per run);
3. else none.

Any token works, with no scopes: the releases are public. The token is sent
only to `api.github.com`: never to the release download hosts, and a redirect
to another host drops it. sonarless-mcp never prints or logs it.

When the API still answers that its limit is spent (HTTP 403 or 429 with no
requests left, or a secondary rate limit), sonarless-mcp falls back to
github.com itself: it reads the latest release's tag from where
`https://github.com/BrainerVirus/sonarless-mcp/releases/latest` redirects
(without downloading the page), or checks that the tag named by `--version`
exists, and downloads the files from
`https://github.com/BrainerVirus/sonarless-mcp/releases/download/<tag>/`. The
checks are the same: the signed `checksums.txt`, the archive's SHA-256 and the
`version` smoke test.

That page does not say when the release was published, so a background
upgrade that had to fall back waits for the next day's check instead of
installing a release that may not have soaked yet. Either way the check counts
as the day's, so a rate-limited machine does not ask again on every command.

If both paths fail, `upgrade` says when the limit resets:

```text
GitHub's API is rate-limited until 14:32; set GH_TOKEN (or log in with gh) and retry
```

## Release signing

Every release's `checksums.txt` carries a [Sigstore](https://www.sigstore.dev/)
keyless signature, `checksums.txt.sigstore.json`, made by this repository's
release workflow on GitHub Actions. `upgrade` and the background run verify it
against that identity before trusting the checksums, and refuse a release whose
signature is missing or made by anyone else. Sigstore's trusted root comes from
its TUF repository, anchored on the TUF root built into the binary and cached
in `<cache dir>/sigstore-tuf`. The check runs in a helper the binary carries
([The verifier helper](#the-verifier-helper)).

To check a download by hand:

```sh
cosign verify-blob \
  --bundle checksums.txt.sigstore.json \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-identity-regexp '^https://github\.com/BrainerVirus/sonarless-mcp/\.github/workflows/release\.yml@refs/heads/main$' \
  checksums.txt
sha256sum --ignore-missing -c checksums.txt
```

### Going back to an unsigned release

Releases up to v0.8.1 were published before signing existed. To go back to one
of them, name it and opt in:

```sh
sonarless-mcp upgrade --version v0.8.1 --allow-unsigned
```

That installs it on its checksum alone. `--allow-unsigned` only accepts a
release that is v0.8.1 or older and older than the installed one; a later
release without a valid signature is always refused.

The install scripts do the same check when `cosign` is on your PATH: they
accept a missing signature only when the release (latest or a pinned
`SONARLESS_MCP_VERSION`) is v0.8.1 or older. Without cosign they check the
SHA-256 only.

## The verifier helper

sonarless-mcp checks signatures with [sigstore-go](https://github.com/sigstore/sigstore-go),
whose dependency tree (Rekor's generated client, go-openapi, gRPC, protobuf,
go-tuf) is about 200 packages. Go runs every linked package's `init` on every
start, so linking it made every command and every stdio bridge pay for a check
only `upgrade` uses. The check therefore runs in a separate executable,
`sonarless-mcp-verify` (`cmd/sonarless-mcp-verify`), the only one that links
sigstore-go. Its code is the same `VerifyBundle` as before
(`internal/sigverify`), with the same checks: the Fulcio chain to the
TUF-distributed trusted root, a Rekor entry or RFC 3161 timestamp, the SCT, the
artifact's digest and the release workflow identity
(`internal/update.ReleaseIdentity`), compiled into the helper. No flag changes
the identity or turns a check off; its one test-only flag reads a trusted-root
snapshot instead of TUF, and sonarless-mcp never passes it.

Release builds embed the helper gzip-compressed, one per platform
(`go run ./scripts/verifierblobs`, then `-tags verifierblob`). During an
upgrade, sonarless-mcp writes it to a new private directory (mode 0700) next to
the installed binary, which the upgrade must be able to write anyway (the
system temp dir if it cannot), runs it on the downloaded `checksums.txt` and
bundle, and removes it. It accepts the signature only if the helper exits 0
**and** prints exactly `verified sha256:<digest of the bytes sonarless-mcp
holds>`; a crash, a silent exit 0 or a confirmation of other bytes is a
refusal. The helper is part of the binary, whose bytes the signed checksums
covered when it was installed, so it needs no check of its own; anyone who can
write to the install directory could replace sonarless-mcp itself.

What does not change: the release archives (still `sonarless-mcp` plus
`LICENSE` and `README.md`), `checksums.txt` and its signature, the install
scripts, the `version` smoke test, `--allow-unsigned` for releases up to v0.8.1
(they have no bundle, so the helper is not run), and the signing identity.
Binaries already installed extract `sonarless-mcp` from the next release as
before, and the binary they install carries its helper. A build without the
helper (`go install`, `go build`) refuses to install any signed release; there
is no fallback that skips the signature. A release cannot ship without it:
`.goreleaser.yaml`'s before hook fails unless all six helpers are built, and
`cmd/sonarless-mcp/deps_test.go` fails if `sonarless-mcp` links sigstore, TUF,
go-openapi, gRPC or protobuf.

Measured on linux/amd64 with release flags (`-s -w`), go1.27.5, 14 cores under
a load average of 13 to 31, so wall times vary by about ±30%; medians of 100
runs (20 for the bridge), before and after runs interleaved, isolated
`SONARLESS_HOME` and a fake `docker` that always fails:

| | before (v0.19.0) | after |
| --- | --- | --- |
| packages linked (`go list -deps ./cmd/sonarless-mcp`) | 607 | 266 |
| of them sigstore, TUF, go-openapi, gRPC, protobuf | 206 | 0 |
| package inits (`GODEBUG=inittrace=1`) | 265 | 115 |
| `sonarless-mcp version` wall | 12.4 to 16.1 ms | 5.7 to 6.2 ms |
| `sonarless-mcp --help` wall | 12.8 to 18.4 ms | 6.4 to 6.5 ms |
| `mcp` stdio bridge, start to first `initialize` reply | 15.4 to 34.7 ms | 10.2 to 11.6 ms |
| max RSS (`version`, `--help`) | 19.0 to 19.5 MB | 8.6 to 8.7 MB |
| binary size | 23.8 MB | 18.4 MB (11.2 MB + 7.3 MB gzip helper) |

The helper runs once per upgrade: writing it, starting it and verifying took
1.5 s with a cold TUF cache and 0.7 s with a warm one, next to the downloads.
The embedded bytes are read-only data that other commands never touch, so they
add nothing to RSS.

The design follows ytrack's (github.com/BrainerVirus/youtrack-cli,
`docs/design/upgrade-verifier.md`), which also weighs shipping the helper in
the archive (rejected: it changes the archive and installer contract, and every
installed binary would install a successor without a helper) and verifying with
the standard library (rejected: thousands of lines of new security-critical
code that could not be shown as strong).
