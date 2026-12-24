#!/usr/bin/env bash
# Writes checksums.txt for the archives in dist/ and signs it with the release
# workflow's identity (cosign keyless). `sonarless-mcp upgrade` refuses a release
# without a valid signature (src/update/signature.rs).
set -euo pipefail
.github/scripts/checksums.sh
cd dist
cosign sign-blob --yes --bundle=checksums.txt.sigstore.json checksums.txt
