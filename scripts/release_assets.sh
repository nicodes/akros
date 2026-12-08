#!/usr/bin/env bash
set -euo pipefail

targets=(
  aarch64-apple-darwin
  aarch64-pc-windows-msvc
  aarch64-unknown-linux-musl
  x86_64-apple-darwin
  x86_64-pc-windows-msvc
  x86_64-unknown-linux-musl
)
version_pattern='^v0\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

next_tag() {
  local bump=$1 tags tag minor patch
  [[ $bump == patch || $bump == minor ]] || return 2
  tags=$(git tag --list --sort=-version:refname)
  while IFS= read -r tag; do
    [[ $tag =~ $version_pattern ]] || continue
    minor=${BASH_REMATCH[1]}
    patch=${BASH_REMATCH[2]}
    if [[ $bump == minor ]]; then
      printf 'v0.%s.0\n' "$(increment "$minor")"
    else
      printf 'v0.%s.%s\n' "$minor" "$(increment "$patch")"
    fi
    return
  done <<< "$tags"
  printf 'v0.0.1\n'
}

increment() {
  local number=$1 digit index suffix=
  for ((index=${#number}-1; index>=0; index--)); do
    digit=${number:index:1}
    if [[ $digit != 9 ]]; then
      printf '%s%d%s\n' "${number:0:index}" "$((digit + 1))" "$suffix"
      return
    fi
    suffix="0$suffix"
  done
  printf '1%s\n' "$suffix"
}

checksums() {
  local tag=$1 target extension name entry
  [[ $tag =~ $version_pattern ]] || { echo 'Expected a v0.y.z release tag' >&2; return 2; }
  local -a archives=()
  for target in "${targets[@]}"; do
    extension=tar.gz
    if [[ $target == *-windows-msvc ]]; then extension=zip; fi
    name="akros-$tag-$target.$extension"
    [[ -f $name && ! -L $name ]] || { echo "Missing regular release archive $name" >&2; return 1; }
    archives+=("$name")
  done
  shopt -s dotglob nullglob
  for entry in *; do
    [[ $entry == SHA256SUMS ]] && continue
    local expected=false
    for name in "${archives[@]}"; do
      [[ $entry == "$name" ]] && expected=true
    done
    [[ $expected == true ]] || { echo "Unexpected release asset $entry" >&2; return 1; }
  done
  sha256sum -- "${archives[@]}"
}

case ${1:-} in
tag)
  [[ $# == 2 ]] || exit 2
  next_tag "$2"
  ;;
checksums|verify)
  [[ $# == 3 ]] || exit 2
  cd -- "$3"
  manifest=$(checksums "$2")
  if [[ $1 == checksums ]]; then
    temporary=$(mktemp .akros-sha256.XXXXXX)
    trap 'rm -f -- "$temporary"' EXIT
    printf '%s\n' "$manifest" > "$temporary"
    mv -T -- "$temporary" SHA256SUMS
  elif [[ ! -f SHA256SUMS || -L SHA256SUMS ]] || ! cmp -s SHA256SUMS <(printf '%s\n' "$manifest"); then
    echo 'The release checksums do not match the archives' >&2
    exit 1
  fi
  ;;
*)
  echo 'Usage: release_assets.sh tag BUMP | checksums TAG DIRECTORY | verify TAG DIRECTORY' >&2
  exit 2
  ;;
esac
