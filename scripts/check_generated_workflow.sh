#!/usr/bin/env bash
set -euo pipefail

binary=$1
fixture=$(mktemp -d)
trap 'rm -rf -- "$fixture"' EXIT

git cat-file blob HEAD:templates/rust-cli/native/ci.yml > "$fixture/expected.yml"
mkdir "$fixture/.akros"
cat > "$fixture/.akros/action.yml" <<EOF
runs:
  using: composite
  steps:
    - uses: nicodes/akros/actions/app@$AKROS_BUILD_SHA  # $AKROS_RELEASE_TAG
EOF
printf '[workspace]\n' > "$fixture/Cargo.toml"
cat > "$fixture/akros.toml" <<'EOF'
version = 2

[[recipes]]
name = "rust-cli"
path = "."

[workflows]
ci = "rust-cli-native"
EOF

(
  cd "$fixture"
  workflow=.github/workflows/ci.yml
  "$binary" workflow render
  cmp expected.yml "$workflow"
  "$binary" template "$workflow" > template.yml
  cmp expected.yml template.yml
  "$binary" workflow check
)
