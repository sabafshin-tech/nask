// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Guide code-mask contract: fenced blocks and inline code spans are
//! blanked with spaces while byte offsets and line structure survive.
//!
//! Line structure is load-bearing: the wiki editorial-hygiene scan maps
//! masked lines back through the source by index, so a mask that
//! consumed a line's newline would shift every finding after it.

use std::fs;
use std::path::PathBuf;

use nask_core::guide::masked_code;

/// The repository root (`crates/nask-core` → `../..`).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

/// One page's source text, from the wiki tree.
fn wiki_page(wiki_path: &str) -> String {
    fs::read_to_string(repo_root().join("wiki").join(wiki_path))
        .unwrap_or_else(|error| panic!("wiki/{wiki_path}: {error}"))
}

/// A fenced page masks to the same line count as its source, and an
/// unmatched inline span never swallows its line's newline.
#[test]
fn masking_preserves_line_structure() {
    let page = wiki_page("guide/validation.md");
    assert!(
        page.contains("```"),
        "the control page must carry a fenced block"
    );
    let masked = masked_code(&page);
    assert_eq!(
        masked.lines().count(),
        page.lines().count(),
        "masking a fenced page must not merge lines"
    );
    let probe = "Prose `unclosed\n\n```text\npreviously v2\n```\n";
    let masked = masked_code(probe);
    assert_eq!(
        masked.lines().count(),
        probe.lines().count(),
        "an unmatched inline span must not consume its line's newline"
    );
}
