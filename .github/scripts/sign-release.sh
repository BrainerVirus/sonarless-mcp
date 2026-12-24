#!/usr/bin/env bash
# Writes checksums.txt for the archives in dist/ and signs it with the release
# workflow's identity (cosign keyless). `sonarless-mcp upgrade` refuses a release
# without a valid signature (src/update/signature.rs).
set -eu
cd dist
for archive in linux_amd64.tar.gz linux_arm64.tar.gz darwin_amd64.tar.gz \
  darwin_arm64.tar.gz windows_amd64.zip windows_arm64.zip; do
  sha256sum "sonarless-mcp_$archive"
done > checksums.txt
cat checksums.txt
cosign sign-blob --yes --bundle=checksums.txt.sigstore.json checksums.txt
