#!/usr/bin/env bash
# Writes dist/checksums.txt. Fails when an archive is missing, is not the one its
# build job made (BUILT_CHECKSUMS is build.yml's output) or is one too many: a
# release publishes every archive in dist/.
set -euo pipefail
cd dist
rm -f checksums.txt
shopt -s dotglob # hidden files would be published too
files=(*)
if [ ${#files[@]} != 6 ]; then
  echo "::error::dist/ holds ${files[*]}, not the six archives" >&2
  exit 1
fi
sum=(sha256sum)
command -v sha256sum > /dev/null || sum=(shasum -a 256)
for archive in linux_amd64.tar.gz linux_arm64.tar.gz darwin_amd64.tar.gz \
  darwin_arm64.tar.gz windows_amd64.zip windows_arm64.zip; do
  file=sonarless-mcp_$archive
  got=$("${sum[@]}" "$file" | cut -c1-64)
  built=$(jq -r --arg name "${archive%%.*}" '.[$name] // ""' <<< "$BUILT_CHECKSUMS" | tr -d '\r')
  if [ "$got" != "$built" ]; then
    echo "::error::$file is not what its build job made ($got, built: ${built:-nothing})" >&2
    exit 1
  fi
  echo "$got  $file"
done > checksums.txt
cat checksums.txt
