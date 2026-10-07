#!/usr/bin/env bash
# Exit codes: 0 = entry found (written to the output file); 3 = no entry for the version; any other code = hard error.

set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: release-notes.sh <version> <output-file>" >&2
  exit 2
fi

version="$1"
output="$2"
changelog="crates/nask-cli/CHANGELOG.md"

if [[ ! -f "${changelog}" ]]; then
  echo "release-notes.sh: ${changelog} not found" >&2
  exit 2
fi

awk -v v="${version}" '
  $0 ~ "^## \\[" v "\\]" { on = 1; next }
  on && $0 ~ "^## \\[" { exit }
  on { print }
' "${changelog}" > "${output}"

if ! grep -q '[^[:space:]]' "${output}"; then
  rm -f "${output}"
  echo "release-notes.sh: no curated entry for ${version}" >&2
  exit 3
fi
