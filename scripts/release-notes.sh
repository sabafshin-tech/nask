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

# parse-changelog exits 1 for a missing version as well as for every other
# failure, so the parsed release list is the only signal that separates them.
releases="$(parse-changelog --json "${changelog}")"
if ! grep -qF "\"version\":\"${version}\"" <<<"${releases}"; then
  echo "release-notes.sh: no curated entry for ${version}" >&2
  exit 3
fi

parse-changelog "${changelog}" "${version}" > "${output}"

if ! grep -q '[^[:space:]]' "${output}"; then
  rm -f "${output}"
  echo "release-notes.sh: no curated entry for ${version}" >&2
  exit 3
fi
