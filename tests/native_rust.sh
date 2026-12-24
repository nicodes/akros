#!/usr/bin/env bash
set -euo pipefail

setup="$PWD/actions/app/native-rust.sh"
temporary=$(mktemp -d)
trap 'rm -rf -- "$temporary"' EXIT
export TOOL_LOG="$temporary/log"
export PATH="$temporary:$PATH"

cat > "$temporary/sudo" <<'FAKE'
#!/usr/bin/env bash
printf 'sudo %s\n' "$*" >> "$TOOL_LOG"
if [[ "$*" == "${FAIL_APT-}" ]]; then exit 51; fi
FAKE
cat > "$temporary/rustup" <<'FAKE'
#!/usr/bin/env bash
[[ $# == 3 && $1 == target && $2 == add ]] || exit 99
printf 'rustup target add %s\n' "$3" >> "$TOOL_LOG"
exit "${FAIL_RUSTUP:-0}"
FAKE
chmod +x "$temporary/sudo" "$temporary/rustup"

apt_update='sudo apt-get update'
apt_install='sudo apt-get install -y musl-tools'
linux_steps="$apt_update"$'\n'"$apt_install"$'\n'
for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
  : > "$TOOL_LOG"
  RUNNER_OS=Linux bash "$setup" "$target"
  [[ $(< "$TOOL_LOG") == "${linux_steps}rustup target add $target" ]]
done
for target in x86_64-apple-darwin aarch64-apple-darwin; do
  : > "$TOOL_LOG"
  RUNNER_OS=macOS bash "$setup" "$target"
  [[ $(< "$TOOL_LOG") == "rustup target add $target" ]]
done
for target in x86_64-pc-windows-msvc aarch64-pc-windows-msvc; do
  : > "$TOOL_LOG"
  RUNNER_OS=Windows bash "$setup" "$target"
  [[ $(< "$TOOL_LOG") == "rustup target add $target" ]]
done

for input in '' all --help 'x86_64-apple-darwin aarch64-apple-darwin'; do
  : > "$TOOL_LOG"
  status=0
  RUNNER_OS=Linux bash "$setup" "$input" 2> "$temporary/error" || status=$?
  [[ "$status" == 64 && ! -s "$TOOL_LOG" ]]
  grep -qx 'native-rust-target requires one Rust target triple' "$temporary/error"
done

target=x86_64-unknown-linux-musl
: > "$TOOL_LOG"
status=0
RUNNER_OS=Linux FAIL_APT='apt-get update' bash "$setup" "$target" || status=$?
[[ "$status" == 51 && $(< "$TOOL_LOG") == "$apt_update" ]]

: > "$TOOL_LOG"
status=0
RUNNER_OS=Linux FAIL_APT='apt-get install -y musl-tools' bash "$setup" "$target" || status=$?
[[ "$status" == 51 && $(< "$TOOL_LOG") == "$apt_update"$'\n'"$apt_install" ]]

: > "$TOOL_LOG"
status=0
RUNNER_OS=Linux FAIL_RUSTUP=52 bash "$setup" "$target" || status=$?
[[ "$status" == 52 && $(< "$TOOL_LOG") == "${linux_steps}rustup target add $target" ]]
