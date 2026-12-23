#!/usr/bin/env bash
# Make the first parent of HEAD available, so that dependency audits can compare with it.
set -euo pipefail

parent=$(git cat-file -p HEAD | awk '/^$/ { exit } $1 == "parent" { print $2; exit }')
if [[ -z "$parent" ]] || git cat-file -e "$parent^{commit}" 2>/dev/null; then
  exit 0
fi

# Only this command gets the token. The empty value drops a login that the checkout kept.
key="http.${GITHUB_SERVER_URL:?}/.extraheader"
login=$(printf 'x-access-token:%s' "${GH_TOKEN:?}" | base64 | tr -d '\r\n')
if ! GIT_TERMINAL_PROMPT=0 GIT_CONFIG_COUNT=2 \
  GIT_CONFIG_KEY_0="$key" GIT_CONFIG_VALUE_0='' \
  GIT_CONFIG_KEY_1="$key" GIT_CONFIG_VALUE_1="AUTHORIZATION: basic $login" \
  git fetch --quiet --no-tags --no-recurse-submodules --depth=1 origin "$parent"; then
  printf '::warning::Could not fetch %s, the first parent of HEAD, so dependency audits are strict\n' "$parent"
fi
