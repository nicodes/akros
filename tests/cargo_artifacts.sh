#!/usr/bin/env bash
set -euo pipefail

helper=${CARGO_TARGET_DIR:-target}/release/examples/cargo_artifacts
if [[ -f $helper.exe ]]; then helper=$helper.exe; fi
[[ -x $helper ]] || { echo 'Missing test artifact helper. Run mise run build first.' >&2; exit 1; }
exec "$helper" "$@"
