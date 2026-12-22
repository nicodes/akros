#!/usr/bin/env bash
# Decide which caches the app setup may touch, and describe the opt-in Cargo target cache.
#
#   caches.sh access  Read AKROS_CACHE and the run identity; write the selected caches and mode.
#   caches.sh target  After the app tools are installed, write the target path and toolchain digest.
set -euo pipefail

output() { printf '%s=%s\n' "$1" "$2" >> "$GITHUB_OUTPUT"; }

digest() {
  local sum
  if command -v sha256sum >/dev/null; then
    sum=$(sha256sum)
  else
    sum=$(shasum -a 256)
  fi
  printf '%s\n' "${sum:0:16}"
}

access() {
  local cargo=false target=false tools=false mode=none token tokens ci
  read -ra tokens <<< "${AKROS_CACHE:-}"
  for token in "${tokens[@]}"; do
    case "$token" in
      cargo) cargo=true ;;
      cargo-target) target=true ;;
      tools) tools=true ;;
      *) printf '::warning::Akros ignores unknown cache %s\n' "${token//[^A-Za-z0-9._-]/?}" ;;
    esac
  done
  # Only the CI workflow may use the caches. Its push to main is the one trusted writer;
  # validation events restore what that push saved and never save.
  ci="$AKROS_REPOSITORY/.github/workflows/ci.yml@"
  if [[ "$AKROS_EVENT" == push && "$AKROS_REF" == refs/heads/main &&
        "$AKROS_WORKFLOW_REF" == "${ci}refs/heads/main" ]]; then
    mode="write"
  elif [[ "$AKROS_EVENT" =~ ^(pull_request|merge_group|workflow_dispatch)$ &&
          "$AKROS_WORKFLOW_REF" == "$ci"* ]]; then
    mode="read"
  fi
  output cargo "$cargo"
  output cargo-target "$target"
  output tools "$tools"
  output mode "$mode"
}

target() {
  local directory=${CARGO_TARGET_DIR:-target} toolchain
  if [[ -z "$directory" || "$directory" == *[$'\n\r']* ]]; then
    printf 'CARGO_TARGET_DIR must be one line for cache: cargo-target\n' >&2
    exit 65
  fi
  if ! toolchain=$(rustc -vV); then
    printf 'cache: cargo-target needs rustc from the app tools\n' >&2
    exit 69
  fi
  # Incremental data is large, changes on every build and does not help clean CI builds.
  if [[ -z "${CARGO_INCREMENTAL+set}" ]]; then
    printf 'CARGO_INCREMENTAL=0\n' >> "$GITHUB_ENV"
  fi
  output path "$directory"
  output toolchain "$(printf '%s\n' "$toolchain" | tr -d '\r' | digest)"
}

case "${1:-}" in
  access) access ;;
  target) target ;;
  *) printf 'Usage: caches.sh access|target\n' >&2; exit 64 ;;
esac
