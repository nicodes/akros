#!/usr/bin/env bash
set -euo pipefail

repo=nicodes/akros
pin_file="$GITHUB_WORKSPACE/.akros/action.yml"
pin=$(awk '/^[[:space:]]*(-[[:space:]]+)?uses[[:space:]]*:/ { print }' "$pin_file")
part='(0|[1-9][0-9]*)'
pattern="^[[:space:]]*-[[:space:]]+uses:[[:space:]]+nicodes/akros/actions/app@([0-9a-f]{40})[[:space:]]+#[[:space:]]+(v$part\.$part\.$part)[[:space:]]*$"
if [[ "$pin" == *$'\n'* || ! "$pin" =~ $pattern ]]; then
  printf 'Expected one pinned Akros action in %s\n' "$pin_file" >&2
  exit 78
fi
sha=${BASH_REMATCH[1]}
tag=${BASH_REMATCH[2]}
if [[ -n "${AKROS_ACTION_REF:-}" && "$AKROS_ACTION_REF" != "$sha" ]]; then
  printf 'Akros action ref %s differs from the app pin %s\n' "$AKROS_ACTION_REF" "$sha" >&2
  exit 78
fi

object=$(gh api "repos/$repo/git/ref/tags/$tag" --jq .object)
for _ in 1 2 3 4 5; do
  object_type=$(jq -er .type <<< "$object")
  object_sha=$(jq -er .sha <<< "$object")
  [[ "$object_sha" =~ ^[0-9a-f]{40}$ ]]
  case "$object_type" in
    commit) break ;;
    tag) object=$(gh api "repos/$repo/git/tags/$object_sha" --jq .object) ;;
    *) printf 'Akros release tag must resolve to a commit\n' >&2; exit 77 ;;
  esac
done
if [[ "$object_type" != commit || "$object_sha" != "$sha" ]]; then
  printf 'Akros release %s does not point at %s\n' "$tag" "$sha" >&2
  exit 77
fi

binary=akros
extension=tar.gz
case "$RUNNER_OS/$RUNNER_ARCH" in
  Linux/X64) target=x86_64-unknown-linux-musl ;;
  Linux/ARM64) target=aarch64-unknown-linux-musl ;;
  macOS/X64) target=x86_64-apple-darwin ;;
  macOS/ARM64) target=aarch64-apple-darwin ;;
  Windows/X64) target=x86_64-pc-windows-msvc; extension=zip; binary=akros.exe ;;
  Windows/ARM64) target=aarch64-pc-windows-msvc; extension=zip; binary=akros.exe ;;
  *) printf 'Akros has no binary for %s/%s\n' "$RUNNER_OS" "$RUNNER_ARCH" >&2; exit 69 ;;
esac

sha256() {
  local digest
  if command -v sha256sum >/dev/null; then
    digest=$(sha256sum "$1")
  else
    digest=$(shasum -a 256 "$1")
  fi
  printf '%s\n' "${digest%% *}"
}

extract_zip_member() {
  local archive=$1 member=$2 output=$3 system_tar tmp
  if command -v unzip >/dev/null; then
    unzip -p "$archive" "$member" > "$output"
    return
  fi
  # Windows runners ship bsdtar, which reads zip archives; Git Bash's GNU tar cannot.
  system_tar=$(cygpath -u "${SYSTEMROOT:-${SystemRoot:-C:\\Windows}}")/System32/tar.exe
  if [[ -x "$system_tar" ]]; then
    "$system_tar" -xOf "$(cygpath -w "$archive")" "$member" > "$output"
    return
  fi
  tmp=$(mktemp -d "$(dirname "$archive")/extract.XXXXXXXX")
  # shellcheck disable=SC2016 # $args is PowerShell, not shell
  powershell.exe -NoProfile -NonInteractive -Command \
    'Expand-Archive -LiteralPath $args[0] -DestinationPath $args[1] -Force' \
    "$(cygpath -w "$archive")" "$(cygpath -w "$tmp")"
  cp "$tmp/$member" "$output"
  rm -rf "$tmp"
}

umask 077
root=$RUNNER_TEMP
if [[ "$RUNNER_OS" == Windows ]]; then root=$(cygpath -u "$root"); fi
cache=$(mktemp -d "$root/akros.XXXXXXXX")
entry="$cache/bin/$sha"
mkdir -p "$entry" "$cache/download"
asset="akros-$tag-$target.$extension"
for attempt in 1 2 3; do
  if gh release download "$tag" --repo "$repo" --pattern "$asset" --pattern SHA256SUMS --dir "$cache/download" --clobber; then
    break
  fi
  if (( attempt == 3 )); then exit 1; fi
  sleep "$attempt"
done
archive="$cache/download/$asset"
digest=$(sha256 "$archive")
expected=$(awk -v asset="$asset" '$2 == asset { print $1 }' "$cache/download/SHA256SUMS")
if [[ "$digest" != "$expected" ]]; then
  printf 'Akros release checksum mismatch for %s\n' "$asset" >&2
  exit 77
fi
gh attestation verify "$archive" --repo "$repo" \
  --signer-workflow "$repo/.github/workflows/release.yml" \
  --source-ref refs/heads/main --source-digest "$sha" --deny-self-hosted-runners
if [[ "$extension" == zip ]]; then
  extract_zip_member "$archive" "$binary" "$entry/$binary"
else
  tar -xOzf "$archive" "$binary" > "$entry/$binary"
fi
chmod 700 "$entry/$binary"
version=$("$entry/$binary" --self-version)
[[ "$version" == "akros $tag ($sha)" ]]
binary_digest=$(sha256 "$entry/$binary")
printf '{"sha":"%s","tag":"%s","asset_sha256":"%s","binary_sha256":"%s","verified_at":%s}\n' \
  "$sha" "$tag" "$digest" "$binary_digest" "$(date +%s)" > "$entry/verified.json"
if [[ "$RUNNER_OS" == Windows ]]; then
  cache=$(cygpath -aw "$cache")
  entry=$(cygpath -aw "$entry")
fi
printf '%s\n' "$entry" >> "$GITHUB_PATH"
printf 'AKROS_CACHE=%s\nAKROS_BIN=%s/%s\n' "$cache" "$entry" "$binary" >> "$GITHUB_ENV"
