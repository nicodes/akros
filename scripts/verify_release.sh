#!/usr/bin/env bash
set -euo pipefail

bash scripts/release_assets.sh verify "$AKROS_RELEASE_TAG" release-dist
for asset in release-dist/*; do
  gh attestation verify "$asset" \
    --repo "$GITHUB_REPOSITORY" \
    --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release.yml" \
    --source-ref refs/heads/main \
    --source-digest "$GITHUB_SHA" \
    --deny-self-hosted-runners
done
