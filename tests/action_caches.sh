#!/usr/bin/env bash
set -euo pipefail

caches="$PWD/actions/app/caches.sh"
temporary=$(mktemp -d)
trap 'rm -rf -- "$temporary"' EXIT
export GITHUB_OUTPUT="$temporary/output" GITHUB_ENV="$temporary/env"
repository=example/app
ci="$repository/.github/workflows/ci.yml"

# access CACHE EVENT REF WORKFLOW_REF: print the outputs on one line.
access() {
  : > "$GITHUB_OUTPUT"
  AKROS_CACHE=$1 AKROS_EVENT=$2 AKROS_REF=$3 AKROS_WORKFLOW_REF=$4 AKROS_REPOSITORY=$repository \
    bash "$caches" access > "$temporary/log"
  paste -sd ' ' "$GITHUB_OUTPUT"
}

# R-SETUP-CACHES: old callers select nothing new, and only trusted CI pushes to main may save.
[[ $(access '' push refs/heads/main "$ci@refs/heads/main") == 'cargo=false cargo-target=false tools=false mode=write' ]]
[[ $(access cargo push refs/heads/main "$ci@refs/heads/main") == 'cargo=true cargo-target=false tools=false mode=write' ]]
[[ $(access ' cargo-target  tools ' push refs/heads/main "$ci@refs/heads/main") == 'cargo=false cargo-target=true tools=true mode=write' ]]
[[ $(access 'cargo cargo-target tools' pull_request refs/pull/7/merge "$ci@refs/pull/7/merge") == *' mode=read' ]]
[[ $(access cargo merge_group refs/heads/gh-readonly-queue/main/pr-7 "$ci@refs/heads/gh-readonly-queue/main/pr-7") == *' mode=read' ]]
[[ $(access cargo workflow_dispatch refs/heads/feature "$ci@refs/heads/feature") == *' mode=read' ]]
[[ $(access cargo workflow_dispatch refs/heads/main "$ci@refs/heads/main") == *' mode=read' ]]

# Pushes elsewhere, other workflows such as releases, other repositories and other events get nothing.
for run in \
  "push refs/heads/feature $ci@refs/heads/feature" \
  "push refs/heads/Main $ci@refs/heads/Main" \
  "push refs/tags/v1.0.0 $ci@refs/tags/v1.0.0" \
  "push refs/heads/main $repository/.github/workflows/release.yml@refs/heads/main" \
  "push refs/heads/main other/app/.github/workflows/ci.yml@refs/heads/main" \
  "pull_request refs/pull/7/merge $repository/.github/workflows/release.yml@refs/pull/7/merge" \
  "workflow_dispatch refs/heads/main $repository/.github/workflows/release.yml@refs/heads/main" \
  "pull_request_target refs/heads/main $ci@refs/heads/main" \
  "schedule refs/heads/main $ci@refs/heads/main" \
  "workflow_run refs/heads/main $ci@refs/heads/main"; do
  read -r event ref workflow <<< "$run"
  [[ $(access 'cargo cargo-target tools' "$event" "$ref" "$workflow") == *' mode=none' ]]
done

# Unknown selections are reported, not silently treated as a known cache.
[[ $(access 'cargo-targets *' push refs/heads/main "$ci@refs/heads/main") == 'cargo=false cargo-target=false tools=false mode=write' ]]
[[ $(grep -c '^::warning::' "$temporary/log") == 2 ]]

# The target cache follows CARGO_TARGET_DIR and binds the exact toolchain.
mkdir "$temporary/bin"
cat > "$temporary/bin/rustc" <<'RUSTC'
#!/usr/bin/env bash
printf 'rustc %s\n' "${FAKE_RUSTC:-1.94.0}"
RUSTC
chmod +x "$temporary/bin/rustc"
target() {
  : > "$GITHUB_OUTPUT"
  : > "$GITHUB_ENV"
  PATH="$temporary/bin:$PATH" bash "$caches" target
}
unset CARGO_TARGET_DIR CARGO_INCREMENTAL
target
grep -qx 'path=target' "$GITHUB_OUTPUT"
grep -qx 'CARGO_INCREMENTAL=0' "$GITHUB_ENV"
toolchain=$(sed -n 's/^toolchain=//p' "$GITHUB_OUTPUT")
[[ "$toolchain" =~ ^[0-9a-f]{16}$ ]]
CARGO_TARGET_DIR=/build/target CARGO_INCREMENTAL=1 target
grep -qx 'path=/build/target' "$GITHUB_OUTPUT"
[[ ! -s "$GITHUB_ENV" ]]
[[ $(sed -n 's/^toolchain=//p' "$GITHUB_OUTPUT") == "$toolchain" ]]
FAKE_RUSTC=1.95.0 target
[[ $(sed -n 's/^toolchain=//p' "$GITHUB_OUTPUT") != "$toolchain" ]]
if CARGO_TARGET_DIR=$'target\npath=elsewhere' target 2>/dev/null; then exit 1; fi
if env PATH="$temporary/missing" /bin/bash "$caches" target 2>/dev/null; then exit 1; fi
if bash "$caches" 2>/dev/null; then exit 1; fi
