#!/usr/bin/env bash
set -euo pipefail

python3 scripts/release_assets.py verify --tag "$AKROS_RELEASE_TAG" --directory release-dist
for asset in release-dist/*; do
  gh attestation verify "$asset" \
    --repo "$GITHUB_REPOSITORY" \
    --signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release.yml" \
    --source-ref refs/heads/main \
    --source-digest "$GITHUB_SHA" \
    --deny-self-hosted-runners
done
