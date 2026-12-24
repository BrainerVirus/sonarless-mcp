#!/usr/bin/env bash
# Writes checksums.txt for the archives in dist/ and signs it with the release
# workflow's identity (cosign keyless). `sonarless-mcp upgrade` refuses a release
# without a valid signature (src/update/signature.rs).
set -euo pipefail
.github/scripts/checksums.sh
cd dist
cosign sign-blob --yes --bundle=checksums.txt.sigstore.json checksums.txt
# Checked as the installers do, before anything is tagged or published: an
# installed copy would refuse a signature that does not verify.
cosign verify-blob --bundle=checksums.txt.sigstore.json \
  --certificate-oidc-issuer=https://token.actions.githubusercontent.com \
  --certificate-identity=https://github.com/BrainerVirus/sonarless-mcp/.github/workflows/release.yml@refs/heads/main \
  checksums.txt
