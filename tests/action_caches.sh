#!/usr/bin/env bash
set -euo pipefail

caches="$PWD/actions/app/caches.sh"
temporary=$(mktemp -d)
trap 'rm -rf -- "$temporary"' EXIT
export GITHUB_OUTPUT="$temporary/output" GITHUB_ENV="$temporary/env"
unset BASH_ENV
repository=example/app
ci="$repository/.github/workflows/ci.yml"

# access CACHE EVENT REF WORKFLOW_REF [JOB_WORKFLOW_REF]: print the outputs on one line.
# HEAD_INPUT, when set (even to an empty string), is passed as the dispatch head input;
# when unset, the variable is absent, as when the step sees no head input at all.
access() {
  : > "$GITHUB_OUTPUT"
  local head_input=()
  if [[ -n "${HEAD_INPUT+set}" ]]; then head_input=("AKROS_DISPATCH_HEAD=$HEAD_INPUT"); fi
  env -u AKROS_DISPATCH_HEAD ${head_input[@]+"${head_input[@]}"} AKROS_CACHE="$1" AKROS_EVENT="$2" AKROS_REF="$3" \
    AKROS_WORKFLOW_REF="$4" AKROS_JOB_WORKFLOW_REF="${5-$4}" AKROS_REPOSITORY="$repository" \
    "$BASH" "$caches" access > "$temporary/log"
  paste -sd ' ' "$GITHUB_OUTPUT"
}
main="$ci@refs/heads/main"
head=0123456789abcdef0123456789abcdef01234567

# R-SETUP-CACHES: old callers select nothing new and see no new output. Trusted runs of main
# code, a push or a dispatch without a head, use saving steps.
[[ $(access '' push refs/heads/main "$main") == 'cargo=false cargo-target=false tools=false mode=write' ]]
[[ ! -s "$temporary/log" ]]
[[ $(access cargo push refs/heads/main "$main") == 'cargo=true cargo-target=false tools=false mode=write' ]]
[[ $(< "$temporary/log") == 'Akros caches use job.workflow_ref and mode write' ]]
[[ $(access ' cargo-target  tools ' push refs/heads/main "$main") == 'cargo=false cargo-target=true tools=true mode=write' ]]
[[ $(access $'cargo\ncargo-target\ttools\n' push refs/heads/main "$main") == 'cargo=true cargo-target=true tools=true mode=write' ]]
[[ $(access cargo workflow_dispatch refs/heads/main "$main") == 'cargo=true cargo-target=false tools=false mode=write' ]]
[[ $(access 'cargo cargo-target tools' pull_request refs/pull/7/merge "$ci@refs/pull/7/merge") == 'cargo=true cargo-target=true tools=true mode=read' ]]
[[ $(< "$temporary/log") == 'Akros caches use job.workflow_ref and mode read' ]]
[[ $(access cargo merge_group refs/heads/gh-readonly-queue/main/pr-7 "$ci@refs/heads/gh-readonly-queue/main/pr-7") == 'cargo=true cargo-target=false tools=false mode=read' ]]
[[ $(access cargo workflow_dispatch refs/heads/feature "$ci@refs/heads/feature") == 'cargo=true cargo-target=false tools=false mode=read' ]]
# A dependency-validation dispatch builds a proposed merge, so it only restores.
[[ $(HEAD_INPUT=$head access cargo workflow_dispatch refs/heads/main "$main") == 'cargo=true cargo-target=false tools=false mode=read' ]]
[[ $(HEAD_INPUT=$head access cargo push refs/heads/main "$main") == 'cargo=true cargo-target=false tools=false mode=write' ]]
# The final-source dispatch sends head as an empty string or omits it; both are trusted.
[[ $(HEAD_INPUT='' access cargo workflow_dispatch refs/heads/main "$main") == 'cargo=true cargo-target=false tools=false mode=write' ]]
[[ $(unset HEAD_INPUT; access cargo workflow_dispatch refs/heads/main "$main") == 'cargo=true cargo-target=false tools=false mode=write' ]]
# Any non-empty head, even whitespace, is a proposed merge.
[[ $(HEAD_INPUT=' ' access cargo workflow_dispatch refs/heads/main "$main") == 'cargo=true cargo-target=false tools=false mode=read' ]]

# Pushes elsewhere, other workflows such as releases, reusable workflows, other repositories
# and other events get nothing.
for run in \
  "push refs/heads/feature $ci@refs/heads/feature" \
  "push refs/heads/Main $ci@refs/heads/Main" \
  "push refs/tags/v1.0.0 $ci@refs/tags/v1.0.0" \
  "push refs/heads/main $repository/.github/workflows/release.yml@refs/heads/main" \
  "push refs/heads/main other/app/.github/workflows/ci.yml@refs/heads/main" \
  "push refs/heads/main $main other/app/.github/workflows/ci.yml@refs/heads/main" \
  "push refs/heads/main $main $repository/.github/workflows/build.yml@refs/heads/main" \
  "pull_request refs/pull/7/merge $ci@refs/pull/7/merge other/app/.github/workflows/ci.yml@refs/heads/main" \
  "pull_request refs/pull/7/merge $repository/.github/workflows/release.yml@refs/pull/7/merge" \
  "workflow_dispatch refs/heads/main $repository/.github/workflows/release.yml@refs/heads/main" \
  "workflow_dispatch refs/heads/main $main $repository/.github/workflows/build.yml@refs/heads/main" \
  "pull_request_target refs/heads/main $main" \
  "schedule refs/heads/main $main" \
  "workflow_run refs/heads/main $main"; do
  read -r event ref workflow job <<< "$run"
  [[ $(access 'cargo cargo-target tools' "$event" "$ref" "$workflow" "${job:-$workflow}") == 'cargo=true cargo-target=true tools=true mode=none' ]]
done
# Without job.workflow_ref, as on GitHub Enterprise Server, github.workflow_ref decides.
[[ $(access cargo push refs/heads/main "$main" '') == 'cargo=true cargo-target=false tools=false mode=write' ]]
[[ $(< "$temporary/log") == 'Akros caches use github.workflow_ref and mode write' ]]
[[ $(access cargo pull_request refs/pull/7/merge "$ci@refs/pull/7/merge" '') == 'cargo=true cargo-target=false tools=false mode=read' ]]
[[ $(access cargo push refs/heads/main "$repository/.github/workflows/release.yml@refs/heads/main" '') == 'cargo=true cargo-target=false tools=false mode=none' ]]
[[ $(access '' push refs/heads/main "$main" '') == 'cargo=false cargo-target=false tools=false mode=write' ]]
[[ ! -s "$temporary/log" ]]

# Unknown selections are reported, not silently treated as a known cache.
[[ $(access $'cargo-targets\n*' push refs/heads/main "$main") == 'cargo=false cargo-target=false tools=false mode=write' ]]
[[ $(grep -c '^::warning::' "$temporary/log") == 2 ]]

# The target cache follows Cargo, then CARGO_TARGET_DIR, and binds the toolchain and image.
mkdir "$temporary/bin" "$temporary/work"
cat > "$temporary/bin/rustc" <<'FAKE'
#!/usr/bin/env bash
[[ "$*" == '-vV' && -n "${FAKE_RUSTC-1.94.0}" ]] || exit 1
printf 'rustc %s\n' "${FAKE_RUSTC-1.94.0}"
FAKE
cat > "$temporary/bin/cargo" <<'FAKE'
#!/usr/bin/env bash
[[ "$*" == 'metadata --format-version 1 --no-deps --offline' ]] || exit 64
if [[ -z "${FAKE_METADATA+set}" ]]; then
  printf 'The Rust toolchain is unavailable in offline mode\n' >&2
  exit 101
fi
printf '%s\n' "$FAKE_METADATA"
FAKE
chmod +x "$temporary/bin/rustc" "$temporary/bin/cargo"
target() {
  : > "$GITHUB_OUTPUT"
  : > "$GITHUB_ENV"
  (cd "$temporary/work" && PATH="$temporary/bin:${TOOLS:-$PATH}" "$BASH" "$caches" target > "$temporary/log")
}
value() { sed -n "s/^$1=//p" "$GITHUB_OUTPUT"; }
unset CARGO_TARGET_DIR CARGO_INCREMENTAL FAKE_METADATA FAKE_RUSTC ImageOS ImageVersion
CARGO_TARGET_DIR=/build/target CARGO_INCREMENTAL=1 ImageOS=ubuntu24 ImageVersion=20261215.1 target
[[ $(value path) == /build/target && $(value image) == ubuntu24 ]]
grep -q '^::warning::cargo metadata failed, so cache: cargo-target uses CARGO_TARGET_DIR: The Rust toolchain is unavailable in offline mode' "$temporary/log"
toolchain=$(value toolchain)
[[ "$toolchain" =~ ^[0-9a-f]{16}$ && ! -s "$GITHUB_ENV" ]]
target
[[ $(value path) == target && $(value image) == self-hosted ]]
grep -q '^::warning::cargo metadata failed, so cache: cargo-target uses target: ' "$temporary/log"
grep -qx 'CARGO_INCREMENTAL=0' "$GITHUB_ENV"
[[ $(value toolchain) == "$toolchain" ]]
status=0
CARGO_TARGET_DIR='' target 2> "$temporary/error" || status=$?
[[ "$status" == 65 && ! -s "$GITHUB_OUTPUT" && ! -s "$GITHUB_ENV" ]]
grep -q 'uses CARGO_TARGET_DIR: ' "$temporary/log"
grep -qx 'cache: cargo-target needs a non-empty CARGO_TARGET_DIR' "$temporary/error"
FAKE_RUSTC=1.95.0 CARGO_TARGET_DIR=/build/target target
[[ $(value path) == /build/target && $(value toolchain) != "$toolchain" ]]
status=0
FAKE_RUSTC='' CARGO_TARGET_DIR=/build/target target 2> "$temporary/error" || status=$?
[[ "$status" == 69 && ! -s "$GITHUB_OUTPUT" && ! -s "$GITHUB_ENV" ]]
grep -qx 'cache: cargo-target needs rustc from the app tools' "$temporary/error"

for metadata in '{}' '{"target_directory":null}' '{"target_directory":7}' '{"target_directory":""}' '{'; do
  FAKE_METADATA=$metadata CARGO_TARGET_DIR=/build/target target 2> "$temporary/error"
  [[ $(value path) == /build/target ]]
  grep -qx '::warning::cargo metadata has no target_directory, so cache: cargo-target uses CARGO_TARGET_DIR' "$temporary/log"
done
metadata='{"target_directory":"/workspace/out"}'
FAKE_METADATA=$metadata CARGO_TARGET_DIR=/build/target CARGO_INCREMENTAL=1 target
[[ $(value path) == /workspace/out && ! -s "$temporary/log" ]]
[[ ! -s "$GITHUB_ENV" && $(value toolchain) == "$toolchain" ]]
# Without jq the fallback is named in a warning.
mkdir "$temporary/tools"
ln -s "$BASH" "$temporary/tools/bash"
for tool in mktemp tr rm; do ln -s "$(command -v "$tool")" "$temporary/tools/$tool"; done
if command -v sha256sum >/dev/null; then
  ln -s "$(command -v sha256sum)" "$temporary/tools/sha256sum"
else
  ln -s "$(command -v shasum)" "$temporary/tools/shasum"
fi
FAKE_METADATA=$metadata CARGO_TARGET_DIR=/build/target TOOLS="$temporary/tools" target
[[ $(value path) == /build/target && $(< "$temporary/log") == '::warning::jq is missing, so cache: cargo-target uses CARGO_TARGET_DIR' ]]

# Unsafe or unknowable target directories stop before any cache step.
ln -s "$temporary" "$temporary/work/linked"
# shellcheck disable=SC2088 # a literal tilde is the value under test
for directory in '' $'target\npath=elsewhere' 'target/*' 'tar?et' 'target[1]' '!target' '~/target' linked; do
  if CARGO_TARGET_DIR=$directory target 2>/dev/null; then exit 1; fi
done
if FAKE_METADATA='{"target_directory":"/out/**"}' CARGO_TARGET_DIR=/build/target target 2>/dev/null; then exit 1; fi
if env -u CARGO_TARGET_DIR PATH="$temporary/missing" "$BASH" "$caches" target 2>/dev/null; then exit 1; fi
if "$BASH" "$caches" 2>/dev/null; then exit 1; fi
