#!/usr/bin/env bash
# Lints the subject a squash merge of this pull request lands on main, which
# release.yml lints again before a release. GitHub's default squash subject
# is the PR title plus " (#N)", except for a PR with exactly one commit: that
# commit's subject plus " (#N)". A subject that passed on the branch can
# still go over commitlint's 100-character header limit once " (#N)" is added.
#
# Environment: PR_TITLE, PR_NUMBER, PR_COMMITS (the PR's commit count) and
# PR_HEAD (its head commit). Run from the repository root, after `npm ci`.
set -u

max=100
status=0

title="$PR_TITLE (#$PR_NUMBER)"
if [ "${#title}" -gt "$max" ]; then
  echo "::warning title=PR title too long::\"$title\" is ${#title} characters, over commitlint's $max once GitHub adds \" (#$PR_NUMBER)\" on a squash merge. Shorten the PR title."
fi
printf '%s\n' "$title" | npx commitlint || status=1

if [ "$PR_COMMITS" = 1 ]; then
  subject=$(git log -1 --format=%s "$PR_HEAD") || exit 1
  squash="$subject (#$PR_NUMBER)"
  if ! printf '%s\n' "$squash" | npx commitlint; then
    echo "::error title=Squash-merge subject fails commitlint::This PR has one commit, so a squash merge uses its subject, not the PR title: \"$squash\" (${#squash} characters) would break the release on main. Reword the commit (git commit --amend, then push) so it passes with \" (#$PR_NUMBER)\" added, or merge with an explicit subject that does."
    status=1
  fi
fi

exit "$status"
