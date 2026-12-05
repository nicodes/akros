#!/usr/bin/env bash
set -euo pipefail

mode=${1:-}
if [[ $# -gt 1 || ( -n "$mode" && "$mode" != --stage ) ]]; then
  printf 'Usage: %s [--stage]\n' "$0" >&2
  exit 64
fi
[[ "$GITHUB_REF" == refs/heads/main ]]
[[ "$AKROS_RELEASE_TAG" =~ ^v0\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]
[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]
if [[ "$mode" != --stage ]]; then
  gh api "repos/$GITHUB_REPOSITORY/immutable-releases" | jq -e '.enabled == true' >/dev/null
fi
bash scripts/verify_release.sh
tag_ref="refs/tags/$AKROS_RELEASE_TAG"
tag_endpoint="repos/$GITHUB_REPOSITORY/git/matching-refs/tags/$AKROS_RELEASE_TAG"

require_unused_tag() {
  gh api "$tag_endpoint" | jq -e --arg ref "$tag_ref" 'all(.[]; .ref != $ref)' >/dev/null
}

require_unused_tag

notes="Akros release built from $GITHUB_SHA."
if existing=$(gh release view "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --json isDraft,isPrerelease,targetCommitish,body 2>/dev/null); then
  jq -e --arg sha "$GITHUB_SHA" --arg notes "$notes" \
    '.isDraft and (.isPrerelease | not) and .targetCommitish == $sha and .body == $notes' <<< "$existing" >/dev/null
else
  gh release create "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" \
    --target "$GITHUB_SHA" --title "$AKROS_RELEASE_TAG" --notes "$notes" --draft
fi
release=$(gh release view "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --json databaseId --jq .databaseId)
expected=$(cd release-dist && sha256sum -- * | LC_ALL=C sort)
uploaded_digests() {
  gh api --paginate "repos/$GITHUB_REPOSITORY/releases/$release/assets" \
    --jq '.[] | "\(.digest | sub("^sha256:"; ""))  \(.name)"' | LC_ALL=C sort
}
if [[ "$(uploaded_digests)" != "$expected" ]]; then
  gh release upload "$AKROS_RELEASE_TAG" release-dist/* --repo "$GITHUB_REPOSITORY" --clobber
fi
[[ "$(uploaded_digests)" == "$expected" ]]
if [[ "$mode" == --stage ]]; then
  gh release view "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --json url --jq .url
  exit
fi
require_unused_tag
gh release edit "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --draft=false
gh release view "$AKROS_RELEASE_TAG" --repo "$GITHUB_REPOSITORY" --json isDraft,isPrerelease,isImmutable \
  | jq -e '(.isDraft | not) and (.isPrerelease | not) and .isImmutable' >/dev/null
created=$(gh api "repos/$GITHUB_REPOSITORY/git/ref/tags/$AKROS_RELEASE_TAG")
jq -e --arg ref "$tag_ref" --arg sha "$GITHUB_SHA" \
  '.ref == $ref and .object.type == "commit" and .object.sha == $sha' <<< "$created" >/dev/null
