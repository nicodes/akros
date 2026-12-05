#!/usr/bin/env bash
set -euo pipefail

[[ "$GITHUB_REF" == refs/heads/main ]]
gh api "repos/$GITHUB_REPOSITORY/immutable-releases" | jq -e '.enabled == true' >/dev/null

notes="Akros release candidate built from $GITHUB_SHA."
if existing=$(gh release view "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --json isDraft,targetCommitish,body 2>/dev/null); then
  jq -e --arg sha "$GITHUB_SHA" --arg notes "$notes" \
    '.isDraft and .targetCommitish == $sha and .body == $notes' <<< "$existing" >/dev/null
else
  gh release create "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" \
    --target "$GITHUB_SHA" --title "$AKROS_RELEASE_TAG" --notes "$notes" --draft --prerelease
fi
gh release upload "$AKROS_RELEASE_TAG" release-dist/* --repo "$GITHUB_REPOSITORY" --clobber
release=$(gh release view "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --json databaseId --jq .databaseId)
expected=$(cd release-dist && sha256sum -- * | LC_ALL=C sort)
uploaded=$(gh api --paginate "repos/$GITHUB_REPOSITORY/releases/$release/assets" \
  --jq '.[] | "\(.digest | sub("^sha256:"; ""))  \(.name)"' | LC_ALL=C sort)
[[ "$uploaded" == "$expected" ]]
gh release edit "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --draft=false
gh release view "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --json isDraft,isImmutable \
  | jq -e '(.isDraft | not) and .isImmutable' >/dev/null
