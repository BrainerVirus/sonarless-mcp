#!/usr/bin/env bash
# Builds the binary for a Rust target and packs it as
# dist/sonarless-mcp_<os>_<arch>.tar.gz (.zip for Windows), the names the
# installers and installed binaries download.
#   build-archive.sh x86_64-unknown-linux-musl linux_amd64
set -eu
target=$1 archive=$2
rustup target add "$target"
cargo zigbuild --release --locked --target "$target"

mkdir -p dist pack
cp LICENSE README.md pack/
case "$archive" in
  windows_*)
    cp "target/$target/release/sonarless-mcp.exe" pack/
    (cd pack && zip -q -9 "../dist/sonarless-mcp_$archive.zip" LICENSE README.md sonarless-mcp.exe)
    ;;
  *)
    cp "target/$target/release/sonarless-mcp" pack/
    # No macOS metadata files.
    COPYFILE_DISABLE=1 tar -C pack -cf - LICENSE README.md sonarless-mcp | gzip -9 > "dist/sonarless-mcp_$archive.tar.gz"
    ;;
esac
ls -l dist
