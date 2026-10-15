#!/usr/bin/env bash
# Regression tests for scripts/release-notes.sh: the extraction branch and --shape.
# Runs as the `release-notes-tests` prek hook; manually, from the repository root:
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

# shape_case <name> <input-file> <expected-file>
shape_case() {
  cp "$2" "${tmp}/case.md"
  "${release_notes}" --shape "${tmp}/case.md"
  compare "$1" "$3" "${tmp}/case.md"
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

shape_case "shape keeps a Highlights block unlabelled at the top" \
  "${tmp}/shape-highlights.md" "${tmp}/expected-shape-highlights.md"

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

shape_case "shape of a Highlights-free file is unchanged" \
  "${tmp}/shape-plain.md" "${tmp}/expected-shape-plain.md"

# --- --shape keeps a Highlights-only file's lines ---

cat > "${tmp}/shape-only.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

Only highlights here.
EOF

printf 'Only highlights here.\n' > "${tmp}/expected-shape-only.md"
shape_case "shape of a Highlights-only file keeps its lines" \
  "${tmp}/shape-only.md" "${tmp}/expected-shape-only.md"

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

shape_case "shape hoists a late Highlights block to the top" \
  "${tmp}/shape-late.md" "${tmp}/expected-shape-late.md"

# --- --shape keeps a Highlights block with #### sub-headings ---

cat > "${tmp}/shape-subheading.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

Intro line.

#### Details

- A curated bullet

### Features

- Add the thing
EOF

cat > "${tmp}/expected-shape-subheading.md" <<'EOF'
Intro line.

#### Details

- A curated bullet

**Added**
- Add the thing
EOF

shape_case "shape keeps a Highlights block with #### sub-headings" \
  "${tmp}/shape-subheading.md" "${tmp}/expected-shape-subheading.md"

# --- --shape keeps a Highlights block that starts with a #### sub-heading ---

cat > "${tmp}/shape-subheading-first.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

#### Breaking changes

- A curated bullet

### Features

- Add the thing
EOF

cat > "${tmp}/expected-shape-subheading-first.md" <<'EOF'
#### Breaking changes

- A curated bullet

**Added**
- Add the thing
EOF

shape_case "shape keeps a Highlights block that starts with a #### sub-heading" \
  "${tmp}/shape-subheading-first.md" "${tmp}/expected-shape-subheading-first.md"

# --- --shape keeps paragraph breaks inside a Highlights block ---

cat > "${tmp}/shape-paragraphs.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

Paragraph one.

Paragraph two.
EOF

printf 'Paragraph one.\n\nParagraph two.\n' > "${tmp}/expected-shape-paragraphs.md"
shape_case "shape keeps paragraph breaks inside a Highlights block" \
  "${tmp}/shape-paragraphs.md" "${tmp}/expected-shape-paragraphs.md"

# --- --shape separates two Highlights blocks in one section ---

cat > "${tmp}/shape-two-blocks.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

Block one.

### Highlights

Block two.
EOF

printf 'Block one.\n\nBlock two.\n' > "${tmp}/expected-shape-two-blocks.md"
shape_case "shape separates two Highlights blocks in one section" \
  "${tmp}/shape-two-blocks.md" "${tmp}/expected-shape-two-blocks.md"

# --- --shape keeps a Highlights block's last line without a trailing newline ---

printf '## [0.1.0] - 2026-10-15\n\n### Highlights\n\nLast line, no newline' \
  > "${tmp}/shape-no-newline.md"
printf 'Last line, no newline\n' > "${tmp}/expected-shape-no-newline.md"
shape_case "shape keeps a Highlights block's last line without a trailing newline" \
  "${tmp}/shape-no-newline.md" "${tmp}/expected-shape-no-newline.md"

# --- --shape drops trailing blank lines after a Highlights block ---

cat > "${tmp}/shape-trailing-blanks.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

Only line.


EOF

printf 'Only line.\n' > "${tmp}/expected-shape-trailing-blanks.md"
shape_case "shape drops trailing blank lines after a Highlights block" \
  "${tmp}/shape-trailing-blanks.md" "${tmp}/expected-shape-trailing-blanks.md"

# --- --shape accepts trailing spaces on the Highlights heading ---

printf '## [0.1.0] - 2026-10-15\n\n### Highlights   \n\nOnly line.\n' \
  > "${tmp}/shape-heading-spaces.md"
printf 'Only line.\n' > "${tmp}/expected-shape-heading-spaces.md"
shape_case "shape accepts trailing spaces on the Highlights heading" \
  "${tmp}/shape-heading-spaces.md" "${tmp}/expected-shape-heading-spaces.md"

# --- --shape keeps a Highlights block with no blank separator before a group ---

cat > "${tmp}/shape-no-separator.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

Only line.
### Features

- Add the thing
EOF

cat > "${tmp}/expected-shape-no-separator.md" <<'EOF'
Only line.

**Added**
- Add the thing
EOF

shape_case "shape keeps a Highlights block with no blank separator before a group" \
  "${tmp}/shape-no-separator.md" "${tmp}/expected-shape-no-separator.md"

# --- --shape keeps a content line starting with a single hash ---

cat > "${tmp}/shape-hash-line.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Highlights

#tag line
EOF

printf '#tag line\n' > "${tmp}/expected-shape-hash-line.md"
shape_case "shape keeps a content line starting with a single hash" \
  "${tmp}/shape-hash-line.md" "${tmp}/expected-shape-hash-line.md"

# --- --shape maps a full labelled fixture byte-for-byte ---

cat > "${tmp}/shape-full.md" <<'EOF'
## [0.1.0] - 2026-10-15

### Features

- Add the thing

### Documentation

- Document the thing

### Bug Fixes

- Fix the thing

### Revert

- Revert the thing

### Miscellaneous

- Chore the thing
EOF

cat > "${tmp}/expected-shape-full.md" <<'EOF'
**Added**
- Add the thing

**Improved**
- Document the thing
- Chore the thing

**Fixed**
- Fix the thing

**Removed**
- Revert the thing
EOF

shape_case "shape maps a full labelled fixture byte-for-byte" \
  "${tmp}/shape-full.md" "${tmp}/expected-shape-full.md"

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
