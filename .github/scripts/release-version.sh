#!/usr/bin/env bash
# semantic-release calls this with the version it decided on, in release.yml's
# plan job (a dry run) and again in its release job.
set -eu
if [ -z "${BUILT_VERSION:-}" ]; then
  echo "version=$1" >> "$GITHUB_OUTPUT"
elif [ "$1" != "$BUILT_VERSION" ]; then
  echo "::error::the binaries were built as $BUILT_VERSION, but this release is $1"
  exit 1
fi
