#!/usr/bin/env bash
set -euo pipefail

test "$GITHUB_EVENT_NAME" = workflow_dispatch
test "$GITHUB_ACTOR" = 'github-actions[bot]'
test "$GITHUB_REF" = refs/heads/main
[[ "$AKROS_BASE" =~ ^[0-9a-f]{40}$ ]]
[[ "$AKROS_HEAD" =~ ^[0-9a-f]{40}$ ]]
test "$GITHUB_SHA" = "$AKROS_BASE"
test "$(git rev-parse --verify HEAD)" = "$AKROS_BASE"
: "${GITHUB_OUTPUT:?}"

if [[ ${AKROS_PR+x} ]]; then
  [[ "$AKROS_PR" =~ ^[1-9][0-9]{0,14}$ ]]
fi

# Native jobs that compare merge commits use the same date on each runner.
if [[ ${AKROS_MERGE_BASE_DATE:-false} == true ]]; then
  base_date=$(git show -s --format=%cI "$AKROS_BASE")
  export GIT_AUTHOR_DATE="$base_date" GIT_COMMITTER_DATE="$base_date"
fi

git -c user.name=Akros -c user.email=akros@example.invalid -c commit.gpgsign=false \
  merge --no-ff --no-edit "$AKROS_HEAD"
test "$(git show -s --format=%P HEAD)" = "$AKROS_BASE $AKROS_HEAD"
tree=$(git show -s --format=%T HEAD)
[[ "$tree" =~ ^[0-9a-f]{40}$ ]]
printf 'tree=%s\n' "$tree" >> "$GITHUB_OUTPUT"
