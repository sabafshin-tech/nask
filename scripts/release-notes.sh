#!/usr/bin/env bash
# Exit codes: 0 = entry found (written to the output file); 3 = no entry for the version; any other code = hard error.
# --shape <file> rewrites a notes file as terse labelled deltas (the prerelease notes shape) instead of extracting;
# a curated Highlights block is rendered unlabelled at the top, keeping its sub-headings and paragraph breaks.

set -euo pipefail

if [[ "${1:-}" == "--shape" ]]; then
  if [[ $# -ne 2 ]]; then
    echo "usage: release-notes.sh --shape <file>" >&2
    exit 2
  fi
  if [[ ! -f "$2" ]]; then
    echo "release-notes.sh: $2 not found" >&2
    exit 2
  fi
  tmp="$(mktemp)"
  awk '
    BEGIN { n = split("Added Improved Fixed Removed", order, " ") }
    /^###[[:space:]]/ {
      group = $0
      sub(/^###[[:space:]]+/, "", group)
      sub(/[[:space:]]+$/, "", group)
      if (group == "Highlights") {
        if (highlights != "") highlights = highlights pending
        label = "Highlights"
      }
      else if (group == "Features") label = "Added"
      else if (group == "Bug Fixes") label = "Fixed"
      else if (group == "Revert") label = "Removed"
      else label = "Improved"
      pending = ""
      heading = 1
      next
    }
    /^####/ {
      if (label == "Highlights") {
        highlights = highlights pending $0 "\n"
        pending = ""
        heading = 0
        next
      }
    }
    /^##/ { label = ""; pending = ""; heading = 1; next }
    /^[[:space:]]*$/ {
      if (label == "Highlights" && !heading) pending = pending "\n"
      next
    }
    {
      if (label == "Highlights") {
        highlights = highlights pending $0 "\n"
        pending = ""
        heading = 0
      }
      else if (label != "") text[label] = text[label] $0 "\n"
    }
    END {
      first = 1
      if (highlights != "") {
        printf "%s", highlights
        first = 0
      }
      for (i = 1; i <= n; i++) {
        if (text[order[i]] != "") {
          if (!first) printf "\n"
          printf "**%s**\n%s", order[i], text[order[i]]
          first = 0
        }
      }
    }
  ' "$2" > "${tmp}"
  mv "${tmp}" "$2"
  exit 0
fi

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
