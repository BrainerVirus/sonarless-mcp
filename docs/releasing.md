# Releasing

Every push to `main` runs CI, then semantic-release picks the version from the
commits since the last tag (`feat` → minor, `fix`/`perf`/`revert` → patch, `!` or
`BREAKING CHANGE:` → major; any other type releases nothing). It updates
`CHANGELOG.md`, tags `vX.Y.Z` and publishes the GitHub Release: generated
notes, binaries for linux/darwin/windows × amd64/arm64, `checksums.txt` and its
cosign keyless signature `checksums.txt.sigstore.json`. Never edit
`CHANGELOG.md`, create a tag or publish a release by hand.

If `main` moves while a release run is working, that run publishes nothing and
the next push's run does. Merge nothing else until the release is out.

## The workflow

`release.yml` has three jobs on purpose: `plan` finds the version, `build`
compiles without secrets or write access, and `release` signs and publishes
without running cargo. Compiling runs code of every crate, so it never moves
next to a token or the signing identity (`upstream.yml` is split the same way).

`.goreleaser.yaml` builds all six platforms with cargo-zigbuild on a macOS
runner (the macOS binaries need Apple's SDK). What builds the signed files is
pinned: zig and cargo-zigbuild by hash in `.github/release/requirements.txt`,
crates by `Cargo.lock`, the compiler by `rust-toolchain.toml`.

## What installed binaries depend on

Installed binaries upgrade themselves from these releases ([upgrading](upgrading.md)):
they check daily and install a release once it is a day old. Changing one of the
following breaks them, so it needs a path for the binaries already out there:

- **The signature's identity**: `release.yml` on `refs/heads/main`.
  `src/update/signature.rs`, `install.sh` and `install.ps1` pin it. Renaming the
  workflow, releasing from a tag or signing anything else changes it, and every
  installed binary then refuses the new release.
- **The names** `sonarless-mcp_<os>_<arch>` (the archives in `.goreleaser.yaml`)
  and `checksums.txt`.
- **The `version` command**, the upgrade's smoke test, with `--version` as
  fallback.
