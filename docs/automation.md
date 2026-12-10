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
| `.github/dependabot.yml` | weekly Go module, npm and GitHub Actions updates: one grouped PR per ecosystem for minor and patch updates, one PR per major |
| `.github/workflows/dependabot-automerge.yml` | turns on auto-merge (squash) for Dependabot's minor and patch PRs; labels the rest `needs-review` |
| `.github/workflows/upstream.yml` + `scripts/upstream/` | daily: checks SonarQube, the scanner image, Go, the SonarQube MCP server, GoReleaser and cosign; smoke-tests the result live; opens the `deps/upstream` PR or issues |
| `.github/workflows/ci-failure-issue.yml` | when `ci` fails on a `dependabot/*` or `deps/upstream` branch, opens one issue for that branch; closes it when CI passes there again |

## Decision table

| Source | Patch | Minor | Major |
|---|---|---|---|
| Go modules, npm, GitHub Actions (Dependabot) | auto-merge | auto-merge | `needs-review` label, human merges |
| `goreleaser/goreleaser-action`, `sigstore/cosign-installer` (Dependabot) | `needs-review` | `needs-review` | `needs-review` |
| SonarQube image (`SONARLESS_SONARQUBE_VERSION`) | bump | bump + review issue | review issue only |
| Scanner image (`SONARLESS_SCANNER_IMAGE`) | bump | bump + review issue | review issue only |
| Go toolchain (`go` line in go.mod) | bump | review issue only | review issue only |
| SonarQube MCP server (`sonarqube-mcp:latest`, no pin) | nothing | review issue | review issue |
| GoReleaser, cosign (pinned in release.yml) | review issue | review issue | review issue |

"Bump" means: the change goes on the `deps/upstream` branch with every other
compatible bump of the day, committed as `fix(deps): bump …`, and the PR
auto-merges only after the live smoke test passed with the new pins and CI is
green. The bump edits only `internal/config/config.go` and
`docs/configuration.md` (images) or `go.mod` (Go).

A review issue for a minor SonarQube, scanner or MCP server release is an
"interesting addition": it carries the release link (and, for the MCP server,
the trimmed release notes) so a human can decide whether sonarless-mcp should
expose, document or default to something new. The release-signing toolchain
(GoReleaser, cosign and their actions) is never changed automatically: it
decides what signs every release, and `internal/update.ReleaseIdentity`
depends on it.

## What needs a human

- Majors of anything, minor Go releases, and every GoReleaser or cosign
  release: read the review issue, bump by hand in a normal PR.
- A `upstream-break` issue: the smoke test or CI fails with an update. A
  failed smoke test closes the `deps/upstream` PR and opens no new one; a red
  CI run keeps that Dependabot or `deps/upstream` PR from auto-merging (the
  ruleset requires CI). The issue closes itself once a later run passes.
- `needs-review` Dependabot PRs.
- Review issues for new features: close them once read; a closed review
  issue is never reopened or opened again for the same version line.

## The daily run

`upstream.yml` runs every day (and on demand, with a `dry_run` input):

1. `go run ./scripts/upstream check --apply --plan plan.json` reads the pins,
   asks Docker Hub, go.dev and the GitHub releases API for the latest
   versions, decides per the table and applies the compatible bumps to the
   checkout.
2. It builds sonarless-mcp and runs
   `go run ./scripts/upstream smoke --binary … --report smoke.json`: an
   isolated instance (`SONARLESS_INSTANCE=upstream-smoke`, its own
   `SONARLESS_HOME` and ports 19233 to 19235, no auto-update) scans a fixture
   Go project with known issues with `sonarless-mcp scan`, which must finish
   with a quality gate, then talks MCP over stdio to `sonarless-mcp mcp`:
   `tools/list` must list `search_sonar_issues_in_projects` (it waits through a
   cold start) and that tool must return the fixture's issues. The instance's
   containers, volumes and network are removed afterwards. The smoke test runs
   even when nothing is bumped, on the current pins and the latest MCP image,
   so an upstream MCP image break is caught too.
3. `go run ./scripts/upstream publish --plan plan.json --smoke smoke.json`
   opens the review issues, then:
   - smoke passed: closes open smoke break issues with a comment; with bumps,
     commits them on `deps/upstream`, force-pushes, creates or updates the PR
     and enables auto-merge (squash); with no bumps, closes a leftover PR.
   - smoke failed: opens (or comments on, or reopens) one break issue for the
     pins it tried and closes the `deps/upstream` PR if one is open.

## Idempotency

Every run can be repeated without duplicating anything:

- Each issue carries a hidden marker,
  `<!-- upstream:kind=review;item=sonarqube-mcp-server;version=1.34 -->`. The
  tool lists open and closed issues with the `upstream` label through the REST
  API (all pages; not the search index, which lags) and matches the marker.
- Review issues: one per item and version line (major.minor; the exact version
  for GoReleaser and cosign). Open or closed, an existing one means "already
  noticed".
- Break issues: one per item and version. A smoke break is keyed by the pins
  it tried (SonarQube, scanner, MCP image); a CI break by its branch. A repeat
  failure comments once per run; a failure after it was closed reopens it.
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
go build -o /tmp/sonarless-mcp ./cmd/sonarless-mcp
SONARLESS_SONARQUBE_VERSION=26.12.0.136340-community \
  go run ./scripts/upstream smoke --binary /tmp/sonarless-mcp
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
