#!/usr/bin/env bash
set -euo pipefail

[[ "$GITHUB_REF" == refs/heads/main ]]
gh api "repos/$GITHUB_REPOSITORY/immutable-releases" | jq -e '.enabled == true' >/dev/null
[[ "$AKROS_RELEASE_TAG" =~ ^v[0-9]{4}\.[0-9]{1,2}\.[0-9]{1,2}-rc\.[1-9][0-9]*$ ]]
[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]
tag_ref="refs/tags/$AKROS_RELEASE_TAG"
tag_endpoint="repos/$GITHUB_REPOSITORY/git/matching-refs/tags/$AKROS_RELEASE_TAG"

require_unused_tag() {
  gh api "$tag_endpoint" | jq -e --arg ref "$tag_ref" 'all(.[]; .ref != $ref)' >/dev/null
}

require_unused_tag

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
require_unused_tag
gh release edit "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --draft=false
gh release view "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --json isDraft,isImmutable \
  | jq -e '(.isDraft | not) and .isImmutable' >/dev/null
created=$(gh api "repos/$GITHUB_REPOSITORY/git/ref/tags/$AKROS_RELEASE_TAG")
jq -e --arg ref "$tag_ref" --arg sha "$GITHUB_SHA" \
  '.ref == $ref and .object.type == "commit" and .object.sha == $sha' <<< "$created" >/dev/null
