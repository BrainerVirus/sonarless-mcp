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

`release.yml` runs three things at once: `ci` (the same checks as a PR), and
`plan`, which finds the version, followed by `build`. When all pass, `release`
signs and publishes. They are separate jobs on purpose: `build` compiles without
secrets or write access, and `release` never runs cargo. Compiling runs code of
every crate, so it never moves next to a token or the signing identity
(`upstream.yml` is split the same way).

`build.yml` builds each platform in a job of its own with cargo-zigbuild, the
macOS ones on a Mac (they need Apple's SDK), and `.github/scripts/build-archive.sh`
packs it. CI calls the same workflow for a quick build: not optimized, from a
cache. A release is fully optimized and restores no cache; its
archives are signed only when they are byte for byte what their build jobs made. What builds the
signed files is pinned: zig and cargo-zigbuild by hash in
`.github/release/requirements.txt`, crates by `Cargo.lock`, the compiler by
`rust-toolchain.toml`.

`.github/scripts/release.mjs` runs semantic-release's engine
(`@semantic-release/core`) with the plugins in `.releaserc.json`, for `plan` with
`--dry-run`. The usual `semantic-release` command would add its npm plugin and a
whole npm, which this project never publishes with.

## What installed binaries depend on

Installed binaries upgrade themselves from these releases ([upgrading](upgrading.md)):
they check daily and install a release once it is a day old. Changing one of the
following breaks them, so it needs a path for the binaries already out there:

- **The signature's identity**: `release.yml` on `refs/heads/main`.
  `src/update/signature.rs`, `install.sh` and `install.ps1` pin it, and
  `.github/scripts/sign-release.sh` checks it before anything is published. Renaming the
  workflow, releasing from a tag or signing anything else changes it, and every
  installed binary then refuses the new release.
- **The names** `sonarless-mcp_<os>_<arch>` (the archives `.github/scripts/build-archive.sh` packs)
  and `checksums.txt`.
- **The `version` command**, the upgrade's smoke test, with `--version` as
  fallback.
