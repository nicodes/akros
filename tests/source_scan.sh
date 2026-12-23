#!/usr/bin/env bash
# Runs the source scan with the real gitleaks on files that Git tracks, ignores or does not know.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
binary=$(cd "$root" && realpath "${CARGO_TARGET_DIR:-target}/release/akros")
leaks=$(mise -C "$root" which gitleaks)
PATH="$(dirname "$leaks"):$PATH"
fixture=$(mktemp -d)
trap 'rm -rf "$fixture"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME=Fixture GIT_COMMITTER_NAME=Fixture
export GIT_AUTHOR_EMAIL=fixture@example.invalid GIT_COMMITTER_EMAIL=fixture@example.invalid
# The temporary folders of the scan, to see that none is left.
export TMPDIR="$fixture/tmp"
mkdir "$TMPDIR"

# A made-up key, in two parts so that no scan finds it in this file.
key="AKIA""Q7XWZ3N5RT2LMBV4"

fail() {
  printf '%s\n' "$1" >&2
  exit 1
}

# scan <expected exit> <expected number of findings> [options]
scan() {
  local expected=$1 count=$2 status=0 found
  shift 2
  output=$("$binary" recipe security "$@" 2>&1) || status=$?
  found=$(grep -c '^error: [a-z-]* in .*:[0-9]*$' <<< "$output" || true)
  [[ $status == "$expected" && $found == "$count" ]] ||
    fail "Expected exit $expected and $count findings, got exit $status and $found: $output"
  [[ "$output" != *"$key"* ]] || fail 'The scan shows the key'
  [[ -z $(ls -A "$TMPDIR") ]] || fail 'The scan left a temporary folder'
}

# finds <file>: the scan finds one key, and only in this file.
finds() {
  scan 1 1
  grep -qxF "error: aws-access-token in $1:1" <<< "$output" || fail "Expected a finding in $1: $output"
}

secret() {
  mkdir -p "$(dirname "$1")"
  printf 'aws_access_key_id = "%s"\n' "$key" > "$1"
}

repo="$fixture/repo"
git init -q --initial-branch=main "$repo"
cd "$repo"
printf 'build/\n*.local\n' > .gitignore
printf 'clean\n' > file.txt
scan 0 0

# A new file, before and after the first commit, and a tracked file.
secret src/new.txt
finds src/new.txt
git add file.txt .gitignore
git commit -qm first
finds src/new.txt
git add src
finds src/new.txt
git commit -qm key
finds src/new.txt

# Nothing of another secret in the same line is in the output.
other="zX8fKq2LmN""4pR7tV9wYb3cDe6"
printf 'token = "%s"; aws_access_key_id = "%s"\n' "$other" "$key" > pair.txt
scan 1 3
[[ "$output" != *"${other:0:5}"* && "$output" != *"${other: -5}"* ]] || fail 'The scan shows a part of a key'
rm pair.txt

# A deleted file that Git still tracks has nothing to scan, and it stops nothing.
rm src/new.txt
scan 0 0
secret other.txt
finds other.txt
rm other.txt
rmdir src 2>/dev/null || true
printf 'a file in place of the folder\n' > src
scan 0 0
rm src
git commit -qam 'remove the key'

# An ignored file is left out, but not a tracked file in the same ignored folder.
secret build/out.txt
secret settings.local
scan 0 0
secret build/tracked.txt
git add -f build/tracked.txt
finds build/tracked.txt
git rm -qf build/tracked.txt

# Unusual names. The output shows a newline as an escape.
secret 'a folder/a file.txt'
finds 'a folder/a file.txt'
rm -r 'a folder'
secret $'two\nlines.txt'
finds 'two\nlines.txt'
rm $'two\nlines.txt'
secret ./-v
finds '-v'
rm ./-v

# The scan does not follow a link out of the repository, also not one in place of a tracked folder.
secret "$fixture/outside/key.txt"
ln -s "$fixture/outside/key.txt" link.txt
ln -s "$fixture/outside" folder
scan 0 0
git add link.txt folder
scan 0 0
git rm -qf link.txt folder
mkdir linked
printf 'clean\n' > linked/key.txt
git add linked
rm -r linked
ln -s "$fixture/outside" linked
scan 0 0
git rm -qrf --cached linked
rm linked

# The path rules and the list of accepted findings start at the root of the repository.
secret docs/example.txt
secret api/docs/example.txt
printf '[extend]\nuseDefault = true\n[[allowlists]]\npaths = ["^docs/"]\n' > .gitleaks.toml
finds api/docs/example.txt
scan 1 1 --config --all-sizes
printf 'api/docs/example.txt:aws-access-token:1\n' > .gitleaksignore
scan 0 0
# These two files count also if Git ignores them.
printf '.gitleaks*\n' >> .gitignore
scan 0 0
rm .gitleaksignore .gitleaks.toml
scan 1 2
scan 1 0 --config
git checkout -q .gitignore
rm -r docs api

# The default limit is 4 MB.
{ head -c 4500000 /dev/zero | tr '\0' '\n'; printf 'aws_access_key_id = "%s"\n' "$key"; } > large.txt
scan 0 0
scan 1 1 --all-sizes
rm large.txt

# A submodule, also without its own .git, and a repository inside this one.
git init -q --initial-branch=main "$fixture/library"
printf 'ignored.txt\n' > "$fixture/library/.gitignore"
printf 'clean\n' > "$fixture/library/file.txt"
git -C "$fixture/library" add .
git -C "$fixture/library" commit -qm library
git -c protocol.file.allow=always submodule --quiet add "$fixture/library" vendor/library
git commit -qm submodule
scan 0 0
secret vendor/library/ignored.txt
scan 0 0
secret vendor/library/new.txt
finds vendor/library/new.txt
GIT_DIR="$repo/.git" GIT_INDEX_FILE="$repo/.git/index" finds vendor/library/new.txt
rm vendor/library/ignored.txt vendor/library/.git
finds vendor/library/new.txt
rm -r vendor/library
mkdir vendor/library
scan 0 0
git clone -q "$fixture/library" nested
secret nested/new.txt
finds nested/new.txt
rm -rf nested

# The scan never passes if Git cannot say which files there are.
printf 'broken' > .git/index
scan 1 0
[[ "$output" == *'Git cannot list the files in '* ]] || fail "Expected the reason: $output"
mkdir -p "$fixture/plain/.git"
cd "$fixture/plain"
secret key.txt
scan 1 0
[[ "$output" == *'Git cannot list the files in '* ]] || fail "Expected the reason: $output"

# A shim of Mise chooses its program from the folder of the repository.
git init -q "$fixture/shim"
cd "$fixture/shim"
printf '[tools]\ngitleaks = "8.30.1"\n' > mise.toml
secret key.txt
mkdir "$fixture/shims"
ln -s "$(command -v mise)" "$fixture/shims/gitleaks"
export PATH="$fixture/shims:$PATH" MISE_TRUSTED_CONFIG_PATHS="$fixture/shim"
finds key.txt
