#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
repo="$fixture/repo"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=Fixture GIT_COMMITTER_NAME=Fixture
export GIT_AUTHOR_EMAIL=fixture@example.invalid GIT_COMMITTER_EMAIL=fixture@example.invalid
export GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z
git init -q --object-format=sha1 --initial-branch=main "$repo"
cd "$repo"
printf 'root\n' > shared.txt
git add shared.txt
git commit -qm root
root_commit=$(git rev-parse HEAD)
printf 'main\n' > shared.txt
git commit -qam main
base=$(git rev-parse HEAD)

git checkout -q --detach "$root_commit"
printf 'dependency\n' > dependency.txt
git add dependency.txt
git commit -qm dependency
head=$(git rev-parse HEAD)

git checkout -q --detach "$root_commit"
printf 'conflict\n' > shared.txt
git commit -qam conflict
conflict=$(git rev-parse HEAD)

export GITHUB_ACTOR='github-actions[bot]' GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF=refs/heads/main
export GITHUB_SHA="$base" AKROS_BASE="$base" AKROS_HEAD="$head"
export GITHUB_OUTPUT="$fixture/outputs" GITHUB_ENV="$fixture/environment"
: > "$GITHUB_ENV"
unset AKROS_PR AKROS_MERGE_BASE_DATE

prepare() {
  env "$@" bash "$root/actions/app/prepare-merge.sh"
}

reset_fixture() {
  git checkout -q --detach "$base"
  : > "$GITHUB_OUTPUT"
}

reject() {
  local label=$1
  shift
  if prepare "$@" > "$fixture/stdout" 2> "$fixture/stderr"; then
    printf 'Merge preparation accepted %s\n' "$label" >&2
    exit 1
  fi
  test ! -s "$GITHUB_OUTPUT"
  test ! -s "$GITHUB_ENV"
}

verify_merge() {
  local tree
  tree=$(git rev-parse 'HEAD^{tree}')
  test "$(git show -s --format=%P)" = "$base $head"
  test "$(cat "$GITHUB_OUTPUT")" = "tree=$tree"
  test "$(git show HEAD:shared.txt)" = main
  test "$(git show HEAD:dependency.txt)" = dependency
  test ! -s "$GITHUB_ENV"
}

reset_fixture
prepare
verify_merge

reset_fixture
prepare AKROS_PR=15 AKROS_MERGE_BASE_DATE=true \
  GIT_AUTHOR_DATE=2026-02-02T00:00:00Z GIT_COMMITTER_DATE=2026-02-02T00:00:00Z
verify_merge
test "$(git show -s --format=%ct HEAD)" = "$(git show -s --format=%ct "$base")"
first_merge=$(git rev-parse HEAD)

reset_fixture
prepare AKROS_MERGE_BASE_DATE=true GIT_AUTHOR_DATE=2026-03-03T00:00:00Z GIT_COMMITTER_DATE=2026-03-03T00:00:00Z
verify_merge
test "$(git rev-parse HEAD)" = "$first_merge"

reset_fixture
reject 'a non-bot actor' GITHUB_ACTOR=ordinary-user
reject 'a push event' GITHUB_EVENT_NAME=push
reject 'a different branch' GITHUB_REF=refs/heads/feature
reject 'a stale dispatch SHA' GITHUB_SHA="$root_commit"
reject 'a malformed head' 'AKROS_HEAD=--no-verify'
reject 'a malformed base' AKROS_BASE=main
reject 'an empty PR number' AKROS_PR=
reject 'an invalid PR number' AKROS_PR=012
reject 'an oversized PR number' AKROS_PR=1234567890123456
reject 'an already merged head' AKROS_HEAD="$root_commit"
test "$(git rev-parse HEAD)" = "$base"

git checkout -q --detach "$root_commit"
reject 'a stale checkout'
test "$(git rev-parse HEAD)" = "$root_commit"

reset_fixture
reject 'a merge conflict' AKROS_HEAD="$conflict"
test "$(git rev-parse HEAD)" = "$base"

printf 'Dependency merge preparation passed\n'
