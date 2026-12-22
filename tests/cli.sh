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
[[ $("$binary" init --help) == *'--with-komizo'* ]]
[[ $("$binary" merge --help) == *'--pr <NUMBER>'* ]]
[[ $("$binary" fix --help) == 'Usage: akros fix delivery-refs'* ]]
[[ "$help_output" == *'fix       Align duplicate references'* ]]

status=0
"$binary" init --stack rust-cli --with-komizo >/dev/null 2>&1 || status=$?
[[ "$status" == 64 ]]
status=0
"$binary" packet verify output source >/dev/null 2>&1 || status=$?
[[ "$status" == 64 ]]
