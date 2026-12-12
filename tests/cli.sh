#!/usr/bin/env bash
set -euo pipefail

binary="${CARGO_TARGET_DIR:-target}/release/akros"
if [[ -x "$binary.exe" ]]; then binary="$binary.exe"; fi
if [[ ! -x "$binary" ]]; then
  printf 'Missing %s. Run mise run build first.\n' "$binary" >&2
  exit 1
fi

# R-CONTRACT-CLI: the bootstrap CLI exposes help, version, and usage errors.
help_output=$("$binary" help)
[[ "$help_output" == 'Usage: akros <command>'$'\n'* ]]
[[ $("$binary" --help) == "$help_output" ]]
[[ $("$binary") == "$help_output" ]]

version_output=$("$binary" version)
[[ "$version_output" =~ ^akros\ [0-9]+\.[0-9]+\.[0-9]+$ ]]
[[ $("$binary" --version) == "$version_output" ]]

status=0
error_output=$("$binary" unknown 2>&1) || status=$?
[[ "$status" == 64 && "$error_output" == 'error: expected one command'* ]]

status=0
"$binary" help extra >/dev/null 2>&1 || status=$?
[[ "$status" == 64 ]]

[[ $("$binary" check --explain C-HELP) == 'C-HELP: '* ]]
[[ $("$binary" check --help) == *'--explain <RULE>'* ]]
[[ $("$binary" init --help) == *'--from-cookbook'* ]]
[[ $("$binary" merge --help) == *'--pr <NUMBER>'* ]]

status=0
"$binary" init --from-cookbook --version v0.0.1 >/dev/null 2>&1 || status=$?
[[ "$status" == 64 ]]

# A selected packet client must receive each argument unchanged. Never retry a failed client.
stub_dir=$(mktemp -d)
trap 'rm -rf -- "$stub_dir"' EXIT
cat > "$stub_dir/client" <<'CLIENT'
#!/bin/sh
printf '%s\n' "$@"
exit 3
CLIENT
chmod +x "$stub_dir/client"
status=0
result=$(KOMIZO_BIN="$stub_dir/client" "$binary" packet verify "output dir" source 2>/dev/null) || status=$?
[[ "$status" != 0 && "$result" == $'packet\nverify\noutput dir\nsource' ]]
