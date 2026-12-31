#!/usr/bin/env bash
# Builds the binary for a Rust target and packs it as
# dist/sonarless-mcp_<os>_<arch>.tar.gz (.zip for Windows), the names the
# installers and installed binaries download.
#   build-archive.sh x86_64-unknown-linux-musl linux_amd64
set -euo pipefail
target=$1 archive=$2
rustup target add "$target"
cargo zigbuild --release --locked --target "$target"

mkdir -p dist
pack=$(mktemp -d)
cp LICENSE NOTICE README.md "$pack/"
case "$archive" in
  windows_*)
    cp "target/$target/release/sonarless-mcp.exe" "$pack/"
    file="$PWD/dist/sonarless-mcp_$archive.zip"
    (cd "$pack" && zip -q -9 "$file" LICENSE NOTICE README.md sonarless-mcp.exe)
    ;;
  *)
    cp "target/$target/release/sonarless-mcp" "$pack/"
    # No macOS metadata files.
    file="$PWD/dist/sonarless-mcp_$archive.tar.gz"
    COPYFILE_DISABLE=1 tar -C "$pack" -cf - LICENSE NOTICE README.md sonarless-mcp | gzip -9 > "$file"
    ;;
esac
ls -l dist

# What this machine can run has to run and know its version, commit and date.
case "$(uname -sm)/$archive" in
  "Linux x86_64/linux_amd64" | "Darwin arm64/darwin_arm64")
    said=$("$pack/sonarless-mcp" version)
    echo "$said"
    grep -qF "sonarless-mcp version ${SONARLESS_BUILD_VERSION:-dev} (" <<< "$said"
    grep -qE '^sonarless-mcp version .* \([0-9]{4}-[0-9]{2}-[0-9]{2}\)$' <<< "$said"
    grep -qE '^commit [0-9a-f]{7,}$' <<< "$said"
    ;;
esac

if [ -n "${GITHUB_OUTPUT:-}" ]; then
  sum=$(python3 -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' "$file")
  echo "$archive=$sum" >> "$GITHUB_OUTPUT"
fi
