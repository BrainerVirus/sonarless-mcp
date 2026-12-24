#!/usr/bin/env bash
# semantic-release succeeds without publishing when main moved on while the
# binaries were built. Says so on the run: a warning when the push that moved
# main has a run of its own to publish them, an error when nothing will.
#
# Environment: BUILT_VERSION, and GITHUB_SHA, the commit this run releases.
set -eu
tag="v$BUILT_VERSION"
# Assigned first: set -e does not see a lookup fail inside a test.
found=$(git ls-remote origin "refs/tags/$tag")
if [ -n "$found" ]; then
  echo "$tag is published."
  exit 0
fi
main=$(git ls-remote origin refs/heads/main)
main=${main%%[[:space:]]*}
if [ -n "$main" ] && [ "$main" != "$GITHUB_SHA" ]; then
  text="$tag was not published: main moved from ${GITHUB_SHA:0:7} to ${main:0:7} during this run. The release run of ${main:0:7} should publish these changes."
  echo "::warning title=Nothing was released::$text"
  echo "> [!WARNING]
> $text" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"
else
  echo "::error title=Nothing was released::$tag was not published, and main has not moved: see the semantic-release step."
  exit 1
fi
