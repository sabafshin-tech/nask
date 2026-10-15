#!/usr/bin/env bash
# Regression tests for scripts/release-notes.sh: the extraction branch and --shape.
# Run from the repository root with mise on PATH:
#   mise exec -- bash scripts/tests/release-notes.test.sh
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "${script_dir}/../.." && pwd)"
release_notes="${repo_root}/scripts/release-notes.sh"

tmp="$(mktemp -d)"
trap 'rm -rf "${tmp}"' EXIT

failures=0

# compare <name> <expected-file> <actual-file>
compare() {
  if diff -u "$2" "$3" >&2; then
    echo "ok: $1"
  else
    echo "FAIL: $1" >&2
    failures=$((failures + 1))
  fi
}

# --- --shape keeps a curated Highlights block, unlabelled, at the top ---

cat > "${tmp}/shape-highlights.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

A hand-written highlight for the release page.
Second highlight line.

### Features

- Add the thing

### Bug Fixes

- Fix the thing

### Revert

- Revert the thing

### Documentation

- Document the thing
EOF

cat > "${tmp}/expected-shape-highlights.md" <<'EOF'
A hand-written highlight for the release page.
Second highlight line.

**Added**
- Add the thing

**Improved**
- Document the thing

**Fixed**
- Fix the thing

**Removed**
- Revert the thing
EOF

cp "${tmp}/shape-highlights.md" "${tmp}/case-shape-highlights.md"
"${release_notes}" --shape "${tmp}/case-shape-highlights.md"
compare "shape keeps a Highlights block unlabelled at the top" \
  "${tmp}/expected-shape-highlights.md" "${tmp}/case-shape-highlights.md"

# --- --shape leaves the labelled groups unchanged when no Highlights block exists ---

cat > "${tmp}/shape-plain.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Features

- Add the thing

### Bug Fixes

- Fix the thing
EOF

cat > "${tmp}/expected-shape-plain.md" <<'EOF'
**Added**
- Add the thing

**Fixed**
- Fix the thing
EOF

cp "${tmp}/shape-plain.md" "${tmp}/case-shape-plain.md"
"${release_notes}" --shape "${tmp}/case-shape-plain.md"
compare "shape of a Highlights-free file is unchanged" \
  "${tmp}/expected-shape-plain.md" "${tmp}/case-shape-plain.md"

# --- --shape keeps a Highlights-only file's lines ---

cat > "${tmp}/shape-only.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

Only highlights here.
EOF

printf 'Only highlights here.\n' > "${tmp}/expected-shape-only.md"
cp "${tmp}/shape-only.md" "${tmp}/case-shape-only.md"
"${release_notes}" --shape "${tmp}/case-shape-only.md"
compare "shape of a Highlights-only file keeps its lines" \
  "${tmp}/expected-shape-only.md" "${tmp}/case-shape-only.md"

# --- --shape hoists a late Highlights block above the labelled groups ---

cat > "${tmp}/shape-late.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Features

- Add the thing

### Highlights

Late highlight.

### Bug Fixes

- Fix the thing
EOF

cat > "${tmp}/expected-shape-late.md" <<'EOF'
Late highlight.

**Added**
- Add the thing

**Fixed**
- Fix the thing
EOF

cp "${tmp}/shape-late.md" "${tmp}/case-shape-late.md"
"${release_notes}" --shape "${tmp}/case-shape-late.md"
compare "shape hoists a late Highlights block to the top" \
  "${tmp}/expected-shape-late.md" "${tmp}/case-shape-late.md"

# --- extraction carries the Highlights block, and shaping the extracted notes keeps it ---

if command -v parse-changelog >/dev/null 2>&1; then
  mkdir -p "${tmp}/repo/crates/nask-cli"
  cat > "${tmp}/repo/crates/nask-cli/CHANGELOG.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

Curated highlight from the changelog.

### Features

- Add the thing
EOF
  (cd "${tmp}/repo" && "${release_notes}" 0.1.0 "${tmp}/extracted.md")
  if grep -q '^### Highlights$' "${tmp}/extracted.md" \
    && grep -q 'Curated highlight from the changelog\.' "${tmp}/extracted.md"; then
    echo "ok: extraction carries the Highlights block"
  else
    echo "FAIL: extraction carries the Highlights block" >&2
    cat "${tmp}/extracted.md" >&2
    failures=$((failures + 1))
  fi
  cp "${tmp}/extracted.md" "${tmp}/extracted-shaped.md"
  "${release_notes}" --shape "${tmp}/extracted-shaped.md"
  printf 'Curated highlight from the changelog.\n\n**Added**\n- Add the thing\n' \
    > "${tmp}/expected-extracted-shaped.md"
  compare "shaping the extracted notes keeps the highlight" \
    "${tmp}/expected-extracted-shaped.md" "${tmp}/extracted-shaped.md"
else
  echo "skip: extraction cases (parse-changelog not on PATH; run via mise exec)" >&2
fi

echo
if [[ "${failures}" -ne 0 ]]; then
  echo "${failures} case(s) failed" >&2
  exit 1
fi
echo "all cases passed"
