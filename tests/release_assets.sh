#!/usr/bin/env bash
set -euo pipefail

assets="$PWD/scripts/release_assets.sh"
temporary=$(mktemp -d)
trap 'rm -rf -- "$temporary"' EXIT
cd "$temporary"
git init --quiet
git -c user.name=Fixture -c user.email=fixture@example.invalid commit --quiet --allow-empty -m 'Fixture commit'
git tag v0.01.8
git tag v0.1.2-rc.1
git tag v1.0.0
git tag 0.99.0
[[ $(bash "$assets" tag patch) == v0.0.1 ]]
[[ $(bash "$assets" tag minor) == v0.0.1 ]]
git tag v0.9.9
git tag v0.10.2
[[ $(bash "$assets" tag patch) == v0.10.3 ]]
[[ $(bash "$assets" tag minor) == v0.11.0 ]]

mkdir dist
for arch in aarch64 x86_64; do
  for system in apple-darwin pc-windows-msvc unknown-linux-musl; do
    extension=tar.gz
    if [[ $system == pc-windows-msvc ]]; then extension=zip; fi
    printf 'release assets fixture\n' > "dist/akros-v0.0.1-$arch-$system.$extension"
  done
done
bash "$assets" checksums v0.0.1 dist
[[ $(wc -l < dist/SHA256SUMS) == 6 ]]
bash "$assets" verify v0.0.1 dist
touch dist/unexpected
if bash "$assets" verify v0.0.1 dist; then exit 1; fi
rm dist/unexpected dist/akros-v0.0.1-aarch64-apple-darwin.tar.gz
if bash "$assets" verify v0.0.1 dist; then exit 1; fi
