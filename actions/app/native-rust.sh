#!/usr/bin/env bash
set -euo pipefail

target=$1
case "$target" in
  ''|all|-*|*[[:space:]]*)
    printf 'native-rust-target requires one Rust target triple\n' >&2
    exit 64 ;;
esac

if [[ "$RUNNER_OS" == Linux ]]; then
  sudo apt-get update
  sudo apt-get install -y musl-tools
fi
rustup target add "$target"
