#!/usr/bin/env bash
# Decide which caches the app setup steps use, and describe the opt-in Cargo target cache.
#
#   caches.sh access  Read AKROS_CACHE and the run identity; write the selected caches and mode.
#   caches.sh target  After the app tools are installed, write the target path and key parts.
#
# The mode only governs these steps. GitHub's cache scopes and the workflow's or job's
# cache-mode decide what a job's token may write.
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
  local cargo=false target=false tools=false mode=none token tokens=() ci
  # Split the whole value on any whitespace, including newlines.
  read -r -d '' -a tokens <<< "${AKROS_CACHE:-}" || true
  for token in ${tokens[@]+"${tokens[@]}"}; do
    case "$token" in
      cargo) cargo=true ;;
      cargo-target) target=true ;;
      tools) tools=true ;;
      *) printf '::warning::Akros ignores unknown cache %s\n' "${token//[^A-Za-z0-9._-]/?}" ;;
    esac
  done
  # Cache access is independent of the merge robot's choice of main proof. Only jobs
  # defined in the repository's own ci.yml use these caches; trusted runs save and
  # validation only restores.
  # GitHub does not document job.workflow_ref for composite actions, and GitHub Enterprise
  # Server lacks it, so an empty value falls back to github.workflow_ref.
  local source=job.workflow_ref workflow=${AKROS_JOB_WORKFLOW_REF:-}
  if [[ -z "$workflow" ]]; then
    source=github.workflow_ref
    workflow=${AKROS_WORKFLOW_REF:-}
  fi
  ci="$AKROS_REPOSITORY/.github/workflows/ci.yml@"
  if [[ "$source" == job.workflow_ref && "$workflow" != "${AKROS_WORKFLOW_REF:-}" ]]; then
    :
  elif [[ "$AKROS_REF" == refs/heads/main && "$workflow" == "${ci}refs/heads/main" &&
          ( "$AKROS_EVENT" == push ||
            "$AKROS_EVENT" == workflow_dispatch && -z "${AKROS_DISPATCH_HEAD:-}" ) ]]; then
    mode="write"
  elif [[ "$AKROS_EVENT" =~ ^(pull_request|merge_group|workflow_dispatch)$ &&
          "$workflow" == "$ci"* ]]; then
    mode="read"
  fi
  if [[ "$cargo$target$tools" == *true* ]]; then
    printf 'Akros caches use %s and mode %s\n' "$source" "$mode"
  fi
  output cargo "$cargo"
  output cargo-target "$target"
  output tools "$tools"
  output mode "$mode"
}

fail() { printf '%s\n' "$1" >&2; exit "$2"; }

target() {
  local directory metadata error toolchain system='' fallback=target image
  if [[ -n "${CARGO_TARGET_DIR+set}" ]]; then fallback=CARGO_TARGET_DIR; fi
  # Ask Cargo first: it honours .cargo/config.toml and CARGO_BUILD_TARGET_DIR.
  error=$(mktemp)
  if ! metadata=$(cargo metadata --format-version 1 --no-deps --offline 2> "$error"); then
    printf '::warning::cargo metadata failed, so cache: cargo-target uses %s: %s\n' \
      "$fallback" "$(tr '\r\n' '  ' < "$error")"
  elif ! command -v jq >/dev/null; then
    printf '::warning::jq is missing, so cache: cargo-target uses %s\n' "$fallback"
  elif ! directory=$(jq -er '.target_directory | strings' <<< "$metadata"); then
    printf '::warning::cargo metadata has no target_directory, so cache: cargo-target uses %s\n' "$fallback"
  fi
  rm -f -- "$error"
  if [[ -z "${directory+set}" ]]; then
    if [[ "$fallback" == CARGO_TARGET_DIR ]]; then directory=$CARGO_TARGET_DIR; else directory=target; fi
  fi
  case "$directory" in
    '') fail 'cache: cargo-target needs a non-empty CARGO_TARGET_DIR' 65 ;;
    *[$'\n\r']*) fail 'cache: cargo-target needs a one-line target directory' 65 ;;
    *[][*?!~]*) fail "cache: cargo-target cannot cache a target directory with * ? [ ] ! or ~: $directory" 65 ;;
  esac
  if [[ -L "$directory" ]]; then
    fail "cache: cargo-target cannot cache a symbolic link: $directory" 65
  fi
  toolchain=$(rustc -vV) || fail 'cache: cargo-target needs rustc from the app tools' 69
  if [[ -r /etc/os-release ]]; then system=$(< /etc/os-release); fi
  # Incremental data is large, changes on every build and does not help clean CI builds.
  if [[ -z "${CARGO_INCREMENTAL+set}" ]]; then
    printf 'CARGO_INCREMENTAL=0\n' >> "$GITHUB_ENV"
  fi
  output path "$directory"
  # The image name and os-release separate distributions and libc; the weekly image version
  # is left out so that main and pull request runs keep sharing entries across updates.
  image=${ImageOS:-self-hosted}
  output image "${image//[^A-Za-z0-9._-]/_}"
  output toolchain "$(printf '%s\n%s\n' "$toolchain" "$system" | tr -d '\r' | digest)"
}

case "${1:-}" in
  access) access ;;
  target) target ;;
  *) fail 'Usage: caches.sh access|target' 64 ;;
esac
