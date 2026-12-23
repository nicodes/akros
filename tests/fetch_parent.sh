#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=Fixture GIT_COMMITTER_NAME=Fixture
export GIT_AUTHOR_EMAIL=fixture@example.invalid GIT_COMMITTER_EMAIL=fixture@example.invalid
export GITHUB_SERVER_URL=https://example.invalid GH_TOKEN=fixture-token

git init -q --initial-branch=main "$fixture/origin"
cd "$fixture/origin"
git config uploadpack.allowAnySHA1InWant true
git commit -q --allow-empty -m root
fetch() { bash "$root/actions/app/fetch-parent.sh"; }

# A root commit has no parent, and a message cannot name one.
git commit -q --amend --allow-empty -m root -m 'parent 1111111111111111111111111111111111111111'
[[ -z $(fetch) ]]
git commit -q --allow-empty -m main
parent=$(git rev-parse HEAD)
git checkout -q -b topic HEAD~1
git commit -q --allow-empty -m topic
git checkout -q main
git merge -q --no-ff -m merge topic

# A checkout with one commit gets the first parent, and keeps no token.
git clone -q --depth=1 "file://$fixture/origin" "$fixture/clone"
cd "$fixture/clone"
if git cat-file -e "$parent^{commit}" 2>/dev/null; then exit 1; fi
[[ -z $(fetch) ]]
git cat-file -e "$parent^{commit}"
if grep -rq "$GH_TOKEN\|extraheader" .git; then exit 1; fi

# A failed fetch only warns.
git clone -q --depth=1 "file://$fixture/origin" "$fixture/offline"
cd "$fixture/offline"
git remote set-url origin "file://$fixture/missing"
[[ $(fetch 2>/dev/null) == "::warning::Could not fetch $parent,"* ]]
