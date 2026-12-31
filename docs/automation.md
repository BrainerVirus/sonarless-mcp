# Dependency and upstream automation

sonarless-mcp keeps its dependencies and the upstreams it wraps current on its
own. Compatible updates merge themselves once CI passes, and semantic-release
releases them (`fix(deps)` cuts a patch). Anything incompatible or worth a
look opens an issue instead and is never merged or released automatically.
There is no LLM in the loop: the decisions come from semver and the table
below.

The pieces:

| Piece | What it does |
|---|---|
| `.github/dependabot.yml` | weekly crate, Go module, npm and GitHub Actions updates, each at least a week old (cooldown; security updates skip it): one grouped PR per ecosystem for minor and patch updates, one PR per major |
| `.github/workflows/workflows.yml` | when `.github/` changes: actionlint, and zizmor's security audit with `.github/zizmor.yml` (every action pinned to a commit) |
| `.github/workflows/dependabot-automerge.yml` | turns on auto-merge (squash) for Dependabot's minor and patch PRs; labels the rest `needs-review` |
| `.github/workflows/upstream.yml` + `scripts/upstream/` | daily: checks SonarQube, the scanner image, Rust, the SonarQube MCP server and cosign; smoke-tests the result live; compares the latest MCP image's tools with the native engine's; opens the `deps/upstream` PR or issues |
| `.github/workflows/vulnerabilities.yml` | Mondays, and when crates or Go code change: cargo-deny on the crates (advisories, licences, sources, bans; `deny.toml`) and govulncheck on the Go tools |
| `.github/workflows/ci-failure-issue.yml` | when `ci` fails on a `dependabot/*` or `deps/upstream` branch, or `vulnerabilities` on `main`, opens one issue for that branch; closes it when the workflow passes there again |

## Decision table

| Source | Patch | Minor | Major |
|---|---|---|---|
| Crates, Go modules, npm, GitHub Actions (Dependabot) | auto-merge | auto-merge | `needs-review` label, human merges |
| `sigstore/cosign-installer`, `sigstore-*` crates (Dependabot) | `needs-review` | `needs-review` | `needs-review` |
| SonarQube image (`SONARLESS_SONARQUBE_VERSION`) | bump | bump + review issue | review issue only |
| Scanner image (`SONARLESS_SCANNER_IMAGE`) | bump | bump + review issue | review issue only |
| Rust toolchain (`channel` in rust-toolchain.toml) | bump | review issue only | review issue only |
| SonarQube MCP server (`sonarqube-mcp:latest`, no pin) | nothing | review issue | review issue |
| cosign (pinned in release.yml) | review issue | review issue | review issue |

"Bump" means: the change goes on the `deps/upstream` branch with every other
compatible bump of the day, committed as `fix(deps): bump …`, and the PR
auto-merges only after the live smoke test passed with the new pins and CI is
green. The bump edits only `src/config.rs` and `docs/configuration.md`
(images) or `rust-toolchain.toml` (Rust).

The Rust version comes from the stable channel manifest, which names only the
newest release: once a new minor is out it opens a review issue, and the pinned
line gets no more patch bumps. `rust-version` in Cargo.toml names a minor, so
only a bump by hand changes it. The `go` line in go.mod builds only the
maintainer tools (`bench/`, `scripts/`) and is not checked.

A review issue for a minor SonarQube, scanner or MCP server release is an
"interesting addition": it carries the release link (and, for the MCP server,
the trimmed release notes) so a human can decide whether sonarless-mcp should
expose, document or default to something new. The release-signing toolchain
(cosign and its action) is never changed automatically: it
decides what signs every release, and `src/update`
depends on it.

## What needs a human

- Majors of anything, minor Rust releases, and every cosign release: read the review issue, bump by hand in a normal PR.
- The tool drift issue ([below](#tool-drift)): the latest sonarqube-mcp
  lists tools the native engine does not serve as they are.
- A `upstream-break` issue: the smoke test or CI fails with an update. A
  failed smoke test closes the `deps/upstream` PR and opens no new one; a red
  CI run keeps that Dependabot or `deps/upstream` PR from auto-merging (the
  ruleset requires CI). The issue closes itself once a later run passes.
- A `vulnerabilities fails on main` issue: update the crate it names. Dependabot
  opens such a PR only for advisories in GitHub's own database, which can lack
  one that RustSec has. If there is no fix yet, ignore the advisory in
  `deny.toml` with the reason. A finding of govulncheck is in Go's standard
  library, the tools' only dependency: raise the `go` line in go.mod. The check
  is not required, so it blocks no merge.
- `needs-review` Dependabot PRs.
- Review issues for new features: close them once read; a closed review
  issue is never reopened or opened again for the same version line.

## The daily run

`upstream.yml` runs every day (and on demand, with a `dry_run` input):

1. `go run ./scripts/upstream check --apply --plan plan.json` reads the pins,
   asks Docker Hub, static.rust-lang.org and the GitHub releases API for the latest
   versions, decides per the table and applies the compatible bumps to the
   checkout.
2. It builds sonarless-mcp (`cargo build --release --locked`) and runs
   `go run ./scripts/upstream smoke --binary … --report smoke.json`: an
   isolated instance (`SONARLESS_INSTANCE=upstream-smoke`, its own
   `SONARLESS_HOME` and ports 19233 to 19235, no auto-update) scans a fixture
   Go project with known issues with `sonarless-mcp scan`, which must finish
   with a quality gate, then talks MCP over stdio to `sonarless-mcp mcp`:
   `tools/list` must list `search_sonar_issues_in_projects` (it waits through a
   cold start) and that tool must return the fixture's issues. The instance's
   containers, volumes and network are removed afterwards. The smoke test runs
   even when nothing is bumped, on the current pins. With `--drift drift.json`
   it then captures the latest MCP image's tools while the instance's
   SonarQube is still up ([Tool drift](#tool-drift)).
3. `go run ./scripts/upstream publish --plan plan.json --smoke smoke.json`
   opens the review issues, then:
   - smoke passed: closes open smoke break issues with a comment; with bumps,
     commits them on `deps/upstream`, force-pushes, creates or updates the PR
     and enables auto-merge (squash); with no bumps, closes a leftover PR.
   - smoke failed: opens (or comments on, or reopens) one break issue for the
     pins it tried and closes the `deps/upstream` PR if one is open.
   - with `--drift drift.json`: opens, updates or closes the tool drift issue.

## Tool drift

The native MCP engine (the default) serves the tools of
`src/native/tools.json`, captured from one sonarqube-mcp release
(`UPSTREAM_VERSION` in `src/native/mod.rs`). When upstream adds, removes or changes a tool,
users of the default engine do not see it, so the daily run checks:

- **Capture.** After the smoke test passed, `smoke --drift` pulls
  `sonarsource/sonarqube-mcp:latest` (or `SONARLESS_MCP_IMAGE`) and starts it
  as the java engine does (HTTP transport, the smoke instance's network,
  `SONARQUBE_TOOLSETS` set to sonarless-mcp's default toolsets, host port
  19236, container `upstream-smoke-drift`), and lists its tools with the
  instance's token. sonarqube-mcp checks the SonarQube server at startup and
  lists tools by its edition, so it needs that live server. If tools.json
  lacks a listed tool, the capture starts the image once more per default
  toolset (`projects` first, which is always on) to find the tool's toolset.
  The report (`drift.json`) holds the image, its digest, the server version
  and the tools verbatim.
- **Compare.** `publish --drift` compares the list with tools.json by name,
  ignoring order: added tools (with their toolsets), removed tools, changed
  tools (input schema, annotations or any other field, with the parameters,
  `required` entries or hints that differ) and, separately as low priority,
  text-only changes (only titles or descriptions, including parameter
  descriptions).
- **Issue.** A difference keeps exactly one `upstream-review` issue,
  "sonarqube-mcp tools differ from the native engine's tools.json", in step:
  created on the first difference, its body edited in place when the
  difference or the image changes, nothing written when it is unchanged.
  When tools.json matches again, the issue gets a comment and closes itself.
  A closed issue stays closed while the difference is the one it holds (a
  maintainer may close it as "not now"); a new difference reopens it. A
  capture that fails (pull, start, token) fails the run; a skipped one (the
  smoke test failed first) does nothing.

A new tool in a toolset the native engine already serves is not served by the
default engine until it is implemented in `src/native`;
`SONARLESS_MCP_ENGINE=java` serves it now. A tool in a toolset with no native
tools is served by java as soon as that toolset is listed in
`SONARLESS_MCP_TOOLSETS` (the default engine turns into java then). Toolsets
outside sonarless-mcp's default (`dependency-risks`, `sources`, …) are not
compared, since neither engine serves them by default. To resolve the issue,
implement or adjust the tools, re-capture tools.json from upstream's
`tools/list` and bump `UPSTREAM_VERSION`.

## Idempotency

Every run can be repeated without duplicating anything:

- Each issue carries a hidden marker,
  `<!-- upstream:kind=review;item=sonarqube-mcp-server;version=1.34 -->`. The
  tool lists open and closed issues with the `upstream` label through the REST
  API (all pages; not the search index, which lags) and matches the marker.
- Review issues: one per item and version line (major.minor; the exact version
  for cosign). Open or closed, an existing one means "already
  noticed".
- Break issues: one per item and version. A smoke break is keyed by the pins
  it tried (SonarQube, scanner, MCP image); a failed workflow by its name and
  branch. A repeat failure comments once per run; a failure after it was closed
  reopens it.
- The tool drift issue: one, keyed
  `<!-- upstream:kind=drift;item=sonarqube-mcp-tools;version=default-toolsets -->`,
  with a fingerprint of the difference
  (`<!-- upstream-tool-drift fingerprint=… -->`). Its body holds nothing
  run-specific, so a rerun on the same image writes nothing.
- `deps/upstream` is one fixed branch. It is pushed only when its tree
  changes, so a rerun neither restarts CI nor resets auto-merge, and the PR is
  updated, never created twice.

Issues get the `upstream` label plus `upstream-break` or `upstream-review` and
are assigned to the maintainer. The workflow creates the labels.

## Dry run

Outside CI the tool changes nothing by default:

```sh
go run ./scripts/upstream check --dry-run
```

prints each decision, the files a bump would change, the PR it would open and
the review issues (and which of them already exist, when `gh` is logged in).
`publish --dry-run` prints the issue and PR actions instead of doing them. In
Actions, run the workflow by hand with `dry_run` checked.

To run the smoke test locally, build a binary and pass the candidate pins as
settings; it uses only the isolated `upstream-smoke` instance:

```sh
cargo build --release --locked
SONARLESS_SONARQUBE_VERSION=26.12.0.136340-community \
  go run ./scripts/upstream smoke --binary target/release/sonarless-mcp --drift /tmp/drift.json
```

The drift capture is optional. To see what publish would do with the drift
issue, dry-run it with the report:

```sh
go run ./scripts/upstream publish --plan /tmp/plan.json --smoke /tmp/smoke.json \
  --drift /tmp/drift.json --dry-run
```

## Setup (maintainer)

Once per repository:

1. **`AUTOMATION_TOKEN`**: a fine-grained personal access token for this
   repository only, with Contents, Pull requests, Issues and Workflows read
   and write. Add it twice: as an Actions secret and as a Dependabot secret
   (workflows that Dependabot triggers can read only Dependabot secrets).
   - It is needed because a push or merge made with `GITHUB_TOKEN` starts no
     workflow: the `deps/upstream` PR would get no CI, and an auto-merge
     enabled with it would land on main without running `release.yml`, so no
     release.
   - Workflows write is needed for Dependabot's GitHub Actions PRs: GitHub
     refuses to merge changes to `.github/workflows/` for a token without it.
     The tool itself never edits a workflow.
2. **Allow auto-merge** in the repository settings (General, Pull Requests).
3. **A ruleset on `main`** that requires the `ci` checks (`commits`, the three
   `test` and three `installers` jobs). Without required checks, auto-merge
   merges at once instead of waiting for CI. Add **Repository admin** as the
   bypass actor. On a personal repository GitHub refuses GitHub Actions as a
   bypass actor, so `release.yml` pushes its release commit and tag with
   `AUTOMATION_TOKEN` (an admin's PAT, which the bypass covers), not
   `GITHUB_TOKEN`. The release commit's `[skip ci]` keeps that push from
   starting another run.

The labels (`upstream`, `upstream-break`, `upstream-review`, `needs-review`)
are created by the `upstream` workflow on its first run.
