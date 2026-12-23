#!/usr/bin/env bash
# Runs the dependency audit with the real cargo audit and a fixed advisory database.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
binary=$(cd "$root" && realpath "${CARGO_TARGET_DIR:-target}/release/akros")
scanner=$(mise -C "$root" which cargo-audit)
leaks=$(mise -C "$root" which gitleaks)
PATH="$(dirname "$scanner"):$(dirname "$leaks"):$PATH"
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
unset GITHUB_ACTIONS GITHUB_EVENT_NAME GITHUB_STEP_SUMMARY GITHUB_WORKFLOW_REF
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=Fixture GIT_COMMITTER_NAME=Fixture
export GIT_AUTHOR_EMAIL=fixture@example.invalid GIT_COMMITTER_EMAIL=fixture@example.invalid

advisories="$fixture/advisories"
git init -q "$advisories"
fence='```'
for flaw in a:1 b:2; do
  mkdir -p "$advisories/crates/flaw-${flaw%:*}"
  cat > "$advisories/crates/flaw-${flaw%:*}/RUSTSEC-2099-000${flaw#*:}.md" <<ADVISORY
${fence}toml
[advisory]
id = "RUSTSEC-2099-000${flaw#*:}"
package = "flaw-${flaw%:*}"
date = "2099-01-01"

[versions]
patched = [">= 2.0.0"]
$fence

# Example flaw

Example.
ADVISORY
done
git -C "$advisories" add -A
git -C "$advisories" commit -qm advisories

lock() {
  printf 'version = 4\n'
  local package
  for package in "$@"; do
    printf '\n[[package]]\nname = "%s"\nversion = "%s"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "%064d"\n' \
      "${package%@*}" "${package#*@}" 0
  done
}

repo="$fixture/repo"
git init -q --initial-branch=main "$repo"
cd "$repo"
mkdir -p .cargo api
printf '[database]\npath = "%s"\nfetch = false\nstale = true\n\n[yanked]\nenabled = false\nupdate_index = false\n' \
  "$advisories" > .cargo/audit.toml
lock flaw-a@1.0.0 | tee Cargo.lock > api/Cargo.lock
git add -A
git commit -qm main
git update-ref refs/remotes/origin/main HEAD

# audit <expected exit> <expected text> [options]
audit() {
  local expected=$1 text=$2 status=0 output
  shift 2
  output=$("$binary" recipe security --cargo api "$@" 2>&1) || status=$?
  if [[ $status != "$expected" || "$output" != *"$text"* ]]; then
    printf 'Expected exit %s with "%s", got exit %s:\n%s\n' "$expected" "$text" "$status" "$output" >&2
    exit 1
  fi
}

# 1. The base has the finding, and the change is about something else.
printf 'change\n' > file.txt
audit 0 'warning: RUSTSEC-2099-0001 api/Cargo.lock: flaw-a 1.0.0: Example flaw (base)'
# Without a path, the lock of the root is also compared with the base.
audit 0 'warning: RUSTSEC-2099-0001 Cargo.lock: flaw-a 1.0.0: Example flaw (base)' --cargo
# 3. A different vulnerable package is new, and the old finding stays a warning.
lock flaw-a@1.0.0 flaw-b@1.0.0 > api/Cargo.lock
audit 1 'error: RUSTSEC-2099-0002'
audit 1 'warning: RUSTSEC-2099-0001'
# Another vulnerable version is no new finding, but a second one is.
lock flaw-a@1.1.0 > api/Cargo.lock
audit 0 'warning: RUSTSEC-2099-0001'
lock flaw-a@1.0.0 flaw-a@1.1.0 > api/Cargo.lock
audit 1 'error: RUSTSEC-2099-0001'
# 4. The change removes the finding.
lock flaw-a@2.0.0 > api/Cargo.lock
audit 0 'compared with the base'
# 2. The change adds the finding to a clean base.
git commit -qam clean
git update-ref refs/remotes/origin/main HEAD
lock flaw-a@1.0.0 > api/Cargo.lock
audit 1 'error: RUSTSEC-2099-0001'

# 5. The schedule and --strict fail for each finding.
git commit -qam finding
git update-ref refs/remotes/origin/main HEAD
audit 0 'compared with the base'
audit 1 'strict, because --strict is set' --strict
GITHUB_EVENT_NAME=schedule audit 1 'strict, because the event is schedule'
# GitHub Actions compares with the first parent, also when Git hides it in a shallow clone.
git commit -q --allow-empty -m topic
export GITHUB_ACTIONS=true GITHUB_EVENT_NAME=push
workflow() {
  export GITHUB_REF=${2:-refs/heads/main}
  export GITHUB_WORKFLOW_REF="example/repo/.github/workflows/$1.yml@$GITHUB_REF"
}
# Only a pull request, a merge group and ci.yml compare. Each other run is strict.
audit 1 'strict, because the event "push" in "" is no'
for name in release deploy security; do
  workflow "$name"
  audit 1 'strict, because the event "push"'
  GITHUB_EVENT_NAME=workflow_dispatch audit 1 'strict, because the event "workflow_dispatch"'
  workflow "$name" refs/tags/v0.1.0
  audit 1 "strict, because the event \"push\" in \"example/repo/.github/workflows/$name.yml@refs/tags/v0.1.0\""
done
GITHUB_EVENT_NAME=merge_group audit 0 'compared with the base'
workflow ci
GITHUB_EVENT_NAME=workflow_dispatch audit 0 'compared with the base'
GITHUB_EVENT_NAME=schedule audit 1 'strict, because the event is schedule'
GITHUB_STEP_SUMMARY="$fixture/summary" audit 0 'warning: RUSTSEC-2099-0001'
[[ $(cat "$fixture/summary") == '- `warning: RUSTSEC-2099-0001 api/Cargo.lock: '*'`' ]]
GITHUB_EVENT_NAME=pull_request audit 1 'HEAD is not the merge commit of the pull request'
workflow other
git checkout -q --detach
git merge -q --no-ff -m merge "$(git commit-tree -p HEAD~1 -m change 'HEAD^{tree}')"
GITHUB_EVENT_NAME=pull_request audit 0 'compared with the base'
git checkout -q main
workflow ci
git clone -q --depth=1 "file://$repo" "$fixture/shallow"
cd "$fixture/shallow"
# 6. The base is missing, or the audit cannot run.
audit 1 'strict, because the base commit'
git fetch -q --depth=1 origin "$(git cat-file -p HEAD | awk '$1 == "parent" { print $2; exit }')"
audit 0 'warning: RUSTSEC-2099-0001'
sed -i "s|$advisories|$fixture/missing|" .cargo/audit.toml
audit 1 'gave no audit result'
unset GITHUB_ACTIONS GITHUB_EVENT_NAME GITHUB_REF GITHUB_WORKFLOW_REF
git update-ref -d refs/remotes/origin/main
audit 1 'strict, because git merge-base'

# The nearest lockfile above a workspace member is used, and a missing one is an error.
mkdir -p api/member
[[ $("$binary" recipe security --plan --cargo api/member) == *'--file api/Cargo.lock' ]]
status=0
"$binary" recipe security --plan --bun >/dev/null 2>&1 || status=$?
[[ $status == 1 ]]
