// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Shared test scratch support: one containment root for every test-created
//! temporary directory, so a test run never sprinkles `nask-*` entries at the
//! temp-dir top level.
//!
//! Contract: scratch directories are unique-named children of
//! `<os temp dir>/nask-test-env` (created owner-only, 0o700 on Unix). Every
//! path handed out by [`scratch_dir`] or [`scratch_path`] is registered for
//! removal on the test thread that created it, so a green run leaves nothing
//! behind and a panicking test still cleans up during unwind. A killed
//! process can outlive the registration; `scripts/gate.sh` prunes aged entries
//! of the root before its test step as the backstop.
//!
//! The module also supplies [`set_vault_author`] for fixtures that drive
//! author-resolving writes: it pins the vault's `author:` config so the
//! documented author chain resolves deterministically without the host's
//! git identity.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

/// The name of the containment root under the OS temp dir.
const ROOT: &str = "nask-test-env";

/// The containment root every test scratch directory lives under:
/// `<os temp dir>/nask-test-env`, created if missing and kept owner-only.
#[must_use]
pub fn scratch_root() -> PathBuf {
    let root = std::env::temp_dir().join(ROOT);
    ensure_root(&root);
    root
}

/// The path `leaf` occupies under the containment root. Nothing is created
/// or removed here; the path is registered for cleanup when the test thread
/// exits, so a file written at it is reaped like a directory.
#[must_use]
pub fn scratch_path(leaf: impl Into<PathBuf>) -> PathBuf {
    let path = scratch_root().join(leaf.into());
    register(path.clone());
    path
}

/// A fresh directory `leaf` under the containment root: any leftover with the
/// same name is cleared first, then the directory is created and registered
/// for cleanup when the test thread exits.
#[must_use]
pub fn scratch_dir(leaf: impl Into<PathBuf>) -> PathBuf {
    let path = scratch_path(leaf);
    let _ = fs::remove_dir_all(&path);
    let _ = fs::create_dir_all(&path);
    path
}

/// Create the containment root if missing, owner-only, tolerating a
/// concurrent creator (the exit code is ignored: a lost race means the
/// directory exists, which is the goal).
fn ensure_root(root: &Path) {
    if !root.is_dir() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let _ = fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(root);
        }
        #[cfg(not(unix))]
        {
            let _ = fs::create_dir_all(root);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(root, fs::Permissions::from_mode(0o700));
    }
}

/// One registered scratch path, removed when its test thread exits.
struct Cleanup {
    path: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if fs::remove_dir_all(&self.path).is_err() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

thread_local! {
    static SCRATCH: RefCell<Vec<Cleanup>> = const { RefCell::new(Vec::new()) };
}

/// Register `path` for removal when the current test thread exits.
fn register(path: PathBuf) {
    SCRATCH.with(|scratch| scratch.borrow_mut().push(Cleanup { path }));
}

/// Pin the vault's `author:` config at `root` to `author`.
///
/// The production author chain (`NASK_ACTOR` env → vault `author:` → git
/// identity) is untouched; this helper supplies the chain's second stage so
/// a fixture resolves deterministically on any host. Fixtures that drive
/// author-resolving writes (comment adds, subtask sets) call it explicitly,
/// because a scratch vault must never depend on the host's global git
/// identity. A process-global `NASK_ACTOR` is deliberately not an option:
/// tests in one binary run on parallel threads, and the variable would leak
/// across cases. An existing `author:` value is replaced.
///
/// # Errors
///
/// The underlying I/O error when `<root>/.nask/nask.yaml` cannot be read or
/// written.
pub fn set_vault_author(root: &Path, author: &str) -> std::io::Result<()> {
    let path = root.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&path)?;
    let pinned = format!("author: \"{author}\"");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    match lines.iter().position(|line| line.starts_with("author:")) {
        Some(index) => lines[index] = pinned,
        None => lines.push(pinned),
    }
    text = lines.join("\n");
    text.push('\n');
    fs::write(&path, text)
}

/// One row of the placement-value parity table: the value, the runtime
/// predicate's verdict, and the editor schema's verdict.
///
/// The schema is a documented superset by exactly one class — the Windows
/// reserved device names it does not encode — so `schema_accepts` is true
/// for every row the runtime accepts and for those device names only.
#[derive(Debug, Clone, Copy)]
pub struct PlacementValueCase {
    /// The `doc_types.<name>.dir` value under test.
    pub value: &'static str,
    /// Whether [`crate::config::is_portable_placement_dir`] accepts it.
    pub runtime_accepts: bool,
    /// Whether the emitted `dir` pattern accepts it in ECMA-262.
    pub schema_accepts: bool,
}

/// The shared placement-value table. The runtime rows are evaluated in
/// `config_test`, the schema rows through the `jsonschema` crate in
/// `editor_test` and in ECMA-262 by `cargo xtask placement`; the Node gate
/// is the authority because JSON Schema consumers use ECMAScript regexes.
pub const PLACEMENT_VALUE_CASES: &[PlacementValueCase] = &[
    // Accepted by both.
    case("reference", true, true),
    case("a/b", true, true),
    case("reference/guides", true, true),
    case("a.b", true, true),
    case("a..b", true, true),
    case("COM0", true, true),
    case("con-notes", true, true),
    // Refused by both.
    case("", false, false),
    case(" a", false, false),
    case("a ", false, false),
    case("a b", false, false),
    case("a\tb", false, false),
    case("a\u{0085}b", false, false),
    case("a\u{FEFF}b", false, false),
    case(".hidden", false, false),
    case(".", false, false),
    case("..", false, false),
    case("a/./b", false, false),
    case("a/../b", false, false),
    case("a//b", false, false),
    case("/abs", false, false),
    case("\\abs", false, false),
    case("a\\b", false, false),
    case("C:", false, false),
    case("C:foo", false, false),
    case("C:/foo", false, false),
    case("x:y", false, false),
    case("//server/share", false, false),
    case("\\\\?\\\\C:\\\\x", false, false),
    case("a\u{0000}b", false, false),
    case("a\u{0001}b", false, false),
    case("a\u{001F}b", false, false),
    case("a\u{007F}b", false, false),
    case("a\u{0080}b", false, false),
    case("a\u{009F}b", false, false),
    case("foo.", false, false),
    case("a/b.", false, false),
    case("a<b", false, false),
    case("a>b", false, false),
    case("a\"b", false, false),
    case("a|b", false, false),
    case("a?b", false, false),
    case("a*b", false, false),
    case("reference\n", false, false),
    // The one superset class: Windows reserved device names, which the
    // runtime refuses and the schema deliberately accepts.
    case("CON", false, true),
    case("PRN", false, true),
    case("AUX", false, true),
    case("NUL", false, true),
    case("nul.txt", false, true),
    case("COM1", false, true),
    case("com9", false, true),
    case("COM\u{00B9}", false, true),
    case("COM\u{00B9}.txt", false, true),
    case("LPT9", false, true),
    case("lpt\u{00B3}.log", false, true),
    case("CONIN$", false, true),
    case("conin$", false, true),
    case("CONOUT$", false, true),
    case("CLOCK$", false, true),
];

/// One table row, const-constructed.
const fn case(
    value: &'static str,
    runtime_accepts: bool,
    schema_accepts: bool,
) -> PlacementValueCase {
    PlacementValueCase {
        value,
        runtime_accepts,
        schema_accepts,
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests unwrap freely")]

    use super::{scratch_dir, scratch_path, scratch_root};
    use std::fs;

    #[test]
    fn scratch_dirs_live_under_the_containment_root() {
        let leaf = format!("nask-test-support-probe-{}", std::process::id());
        let dir = scratch_dir(&leaf);
        assert_eq!(dir, scratch_root().join(&leaf));
        assert_eq!(dir.parent(), Some(scratch_root().as_path()));
        assert!(dir.is_dir(), "the scratch directory is created");
        assert_eq!(scratch_path(&leaf), scratch_root().join(&leaf));
    }

    #[test]
    #[cfg(unix)]
    fn the_containment_root_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(scratch_root()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "the containment root is owner-only");
    }
}
