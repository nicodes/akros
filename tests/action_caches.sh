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
access() {
  : > "$GITHUB_OUTPUT"
  AKROS_CACHE=$1 AKROS_EVENT=$2 AKROS_REF=$3 AKROS_WORKFLOW_REF=$4 AKROS_JOB_WORKFLOW_REF=${5-$4} \
    AKROS_REPOSITORY=$repository bash "$caches" access > "$temporary/log"
  paste -sd ' ' "$GITHUB_OUTPUT"
}

# R-SETUP-CACHES: old callers select nothing new, and only CI pushes to main use saving steps.
[[ $(access '' push refs/heads/main "$ci@refs/heads/main") == 'cargo=false cargo-target=false tools=false mode=write' ]]
[[ $(access cargo push refs/heads/main "$ci@refs/heads/main") == 'cargo=true cargo-target=false tools=false mode=write' ]]
[[ $(access ' cargo-target  tools ' push refs/heads/main "$ci@refs/heads/main") == 'cargo=false cargo-target=true tools=true mode=write' ]]
[[ $(access $'cargo\ncargo-target\ttools\n' push refs/heads/main "$ci@refs/heads/main") == 'cargo=true cargo-target=true tools=true mode=write' ]]
[[ $(access 'cargo cargo-target tools' pull_request refs/pull/7/merge "$ci@refs/pull/7/merge") == 'cargo=true cargo-target=true tools=true mode=read' ]]
[[ $(access cargo merge_group refs/heads/gh-readonly-queue/main/pr-7 "$ci@refs/heads/gh-readonly-queue/main/pr-7") == 'cargo=true cargo-target=false tools=false mode=read' ]]
[[ $(access cargo workflow_dispatch refs/heads/feature "$ci@refs/heads/feature") == 'cargo=true cargo-target=false tools=false mode=read' ]]
[[ $(access cargo workflow_dispatch refs/heads/main "$ci@refs/heads/main") == 'cargo=true cargo-target=false tools=false mode=read' ]]

# Pushes elsewhere, other workflows such as releases, reusable workflows, other repositories
# and other events get nothing.
for run in \
  "push refs/heads/feature $ci@refs/heads/feature" \
  "push refs/heads/Main $ci@refs/heads/Main" \
  "push refs/tags/v1.0.0 $ci@refs/tags/v1.0.0" \
  "push refs/heads/main $repository/.github/workflows/release.yml@refs/heads/main" \
  "push refs/heads/main other/app/.github/workflows/ci.yml@refs/heads/main" \
  "push refs/heads/main $ci@refs/heads/main other/app/.github/workflows/ci.yml@refs/heads/main" \
  "push refs/heads/main $ci@refs/heads/main $repository/.github/workflows/build.yml@refs/heads/main" \
  "pull_request refs/pull/7/merge $ci@refs/pull/7/merge other/app/.github/workflows/ci.yml@refs/heads/main" \
  "pull_request refs/pull/7/merge $repository/.github/workflows/release.yml@refs/pull/7/merge" \
  "workflow_dispatch refs/heads/main $repository/.github/workflows/release.yml@refs/heads/main" \
  "pull_request_target refs/heads/main $ci@refs/heads/main" \
  "schedule refs/heads/main $ci@refs/heads/main" \
  "workflow_run refs/heads/main $ci@refs/heads/main"; do
  read -r event ref workflow job <<< "$run"
  [[ $(access 'cargo cargo-target tools' "$event" "$ref" "$workflow" "${job:-$workflow}") == 'cargo=true cargo-target=true tools=true mode=none' ]]
done
# Without job.workflow_ref the steps cannot tell a reusable workflow apart, so they use nothing.
[[ $(access cargo push refs/heads/main "$ci@refs/heads/main" '') == 'cargo=true cargo-target=false tools=false mode=none' ]]
grep -q '^::notice::' "$temporary/log"

# Unknown selections are reported, not silently treated as a known cache.
[[ $(access $'cargo-targets\n*' push refs/heads/main "$ci@refs/heads/main") == 'cargo=false cargo-target=false tools=false mode=write' ]]
[[ $(grep -c '^::warning::' "$temporary/log") == 2 ]]

# The target cache follows Cargo, then CARGO_TARGET_DIR, and binds the toolchain and image.
mkdir "$temporary/bin" "$temporary/work"
cat > "$temporary/bin/rustc" <<'FAKE'
#!/usr/bin/env bash
printf 'rustc %s\n' "${FAKE_RUSTC:-1.94.0}"
FAKE
cat > "$temporary/bin/cargo" <<'FAKE'
#!/usr/bin/env bash
[[ "$*" == 'metadata --format-version 1 --no-deps --offline' && -n "${FAKE_TARGET:-}" ]] || exit 101
printf '{"packages":[],"target_directory":"%s"}\n' "$FAKE_TARGET"
FAKE
chmod +x "$temporary/bin/rustc" "$temporary/bin/cargo"
target() {
  : > "$GITHUB_OUTPUT"
  : > "$GITHUB_ENV"
  (cd "$temporary/work" && PATH="$temporary/bin:$PATH" bash "$caches" target)
}
value() { sed -n "s/^$1=//p" "$GITHUB_OUTPUT"; }
unset CARGO_TARGET_DIR CARGO_INCREMENTAL FAKE_TARGET ImageOS ImageVersion
target
[[ $(value path) == target && $(value image) == self-hosted-0 ]]
grep -qx 'CARGO_INCREMENTAL=0' "$GITHUB_ENV"
toolchain=$(value toolchain)
[[ "$toolchain" =~ ^[0-9a-f]{16}$ ]]
CARGO_TARGET_DIR=/build/target CARGO_INCREMENTAL=1 ImageOS=ubuntu24 ImageVersion=20261215.1 target
[[ $(value path) == /build/target && $(value image) == ubuntu24-20261215.1 ]]
[[ ! -s "$GITHUB_ENV" && $(value toolchain) == "$toolchain" ]]
FAKE_TARGET=/workspace/out CARGO_TARGET_DIR=/build/target target
[[ $(value path) == /workspace/out ]]
FAKE_RUSTC=1.95.0 target
[[ $(value toolchain) != "$toolchain" ]]

# Unsafe or unknowable target directories stop before any cache step.
ln -s "$temporary" "$temporary/work/linked"
# shellcheck disable=SC2088 # a literal tilde is the value under test
for directory in '' $'target\npath=elsewhere' 'target/*' 'tar?et' 'target[1]' '!target' '~/target' linked; do
  if CARGO_TARGET_DIR=$directory target 2>/dev/null; then exit 1; fi
done
if FAKE_TARGET='/out/**' target 2>/dev/null; then exit 1; fi
if env -u CARGO_TARGET_DIR PATH="$temporary/missing" /bin/bash "$caches" target 2>/dev/null; then exit 1; fi
if bash "$caches" 2>/dev/null; then exit 1; fi
