#!/usr/bin/env bash
# Writes dist/checksums.txt; fails when an archive is missing.
set -euo pipefail
cd dist
sum=(sha256sum)
command -v sha256sum > /dev/null || sum=(shasum -a 256)
for archive in linux_amd64.tar.gz linux_arm64.tar.gz darwin_amd64.tar.gz \
  darwin_arm64.tar.gz windows_amd64.zip windows_arm64.zip; do
  "${sum[@]}" "sonarless-mcp_$archive"
done | tr -d '*' > checksums.txt
cat checksums.txt
