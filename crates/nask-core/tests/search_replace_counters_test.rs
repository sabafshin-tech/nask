// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The `search_replace` anchor-only counters.
//!
//! The counters are process-global statics, so this binary runs them in
//! ISOLATION — one test per file, exact deltas provable — while the
//! shared `unified_test.rs` binary proves direction only.
//!
//! Contract: four fault counters per declared guard class —
//! `anchor_miss`, `ambiguity`, `stale`, `false_reject` — plus a `calls`
//! total.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::telemetry::{
    SearchReplaceClass, SearchReplaceCounters, SearchReplaceFault, search_replace_counters,
};
use nask_core::unified;
use nask_core::vault::Vault;

fn temp_vault(name: &str) -> Vault {
    let root = nask_core::test_support::scratch_path(format!(
        "nask-sreplace-counters-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    Vault::init(&root, "NASK").expect("vault init")
}

/// A schema-conformant doc with a unique anchor line (`body`).
fn doc_text() -> String {
    "---\nid: NASK-aaaaaa\ntype: doc\ntitle: Example\ncreated: now\nupdated: now\nowner: alice\n---\n\n# Example\n\n## Details\n\nbody\n\n## Summary\n\nsummary\n\n## Context\n\ncontext\n\n## Related\n\nrelated\n\n## History\n\n- 2026-08-01T10:00:00Z created\n".to_string()
}

fn write_doc(vault: &Vault, stem: &str, text: &str) {
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(vault.docs_dir().join(format!("{stem}.md")), text).unwrap();
}

/// The exact-delta proof the shared binary cannot give: every fault class
/// bumps exactly once on its own trigger, per class.
#[test]
fn the_four_fault_counters_track_their_exact_triggers_per_class() {
    let vault = temp_vault("exact");
    write_doc(&vault, "example", &doc_text());

    // Success bumps `calls` and nothing else.
    assert_eq!(
        search_replace_counters(SearchReplaceClass::AnchorOnly),
        SearchReplaceCounters::default(),
        "process start carries zeroed counters"
    );
    unified::search_replace_anchor_only(&vault, "example", "", "body", "counter one", false)
        .expect("anchor-only applies");
    assert_eq!(
        search_replace_counters(SearchReplaceClass::AnchorOnly),
        SearchReplaceCounters {
            calls: 1,
            ..SearchReplaceCounters::default()
        },
        "a success bumps only the call total"
    );

    // Anchor miss.
    let _ = unified::search_replace_anchor_only(&vault, "example", "", "no such line", "x", false)
        .expect_err("miss rejects");
    assert_eq!(
        search_replace_counters(SearchReplaceClass::AnchorOnly),
        SearchReplaceCounters {
            calls: 2,
            anchor_miss: 1,
            ..SearchReplaceCounters::default()
        }
    );

    // Ambiguity: a second identical anchor line.
    let mut text = doc_text();
    text.push_str("\nbody\n");
    write_doc(&vault, "example", &text);
    let _ = unified::search_replace_anchor_only(&vault, "example", "", "body", "x", false)
        .expect_err("ambiguity rejects");
    assert_eq!(
        search_replace_counters(SearchReplaceClass::AnchorOnly),
        SearchReplaceCounters {
            calls: 3,
            anchor_miss: 1,
            ambiguity: 1,
            ..SearchReplaceCounters::default()
        }
    );

    // Back to the unique-anchor fixture for the stale checks.
    write_doc(&vault, "example", &doc_text());

    // Stale supplied token on the anchor-only class: `stale` bumps; the
    // anchor still resolves clean against the live bytes, so this is
    // ALSO the false-reject class (the friction the opt-out removes).
    let _ =
        unified::search_replace_anchor_only(&vault, "example", "sha256:stale", "body", "x", false)
            .expect_err("stale rejects");
    assert_eq!(
        search_replace_counters(SearchReplaceClass::AnchorOnly),
        SearchReplaceCounters {
            calls: 4,
            anchor_miss: 1,
            ambiguity: 1,
            stale: 1,
            false_reject: 1,
        },
        "the anchor-only class keeps its own tallies"
    );

    // Stale on the token-bound default: its own class tally, and the
    // anchor-only counters stay untouched.
    let _ = unified::search_replace(&vault, "example", "sha256:stale", "summary", "x", false)
        .expect_err("stale token-bound rejects");
    assert_eq!(
        search_replace_counters(SearchReplaceClass::TokenBound),
        SearchReplaceCounters {
            calls: 1,
            stale: 1,
            false_reject: 1,
            ..SearchReplaceCounters::default()
        }
    );
    assert_eq!(
        search_replace_counters(SearchReplaceClass::AnchorOnly),
        SearchReplaceCounters {
            calls: 4,
            anchor_miss: 1,
            ambiguity: 1,
            stale: 1,
            false_reject: 1,
        },
        "classes are tallied independently"
    );

    // The default missing token is the typed required class, not a fault
    // in this counter set (the `precondition_required` counter owns it).
    let _ = unified::search_replace(&vault, "example", "", "body", "x", false)
        .expect_err("missing token rejects");
    assert_eq!(
        search_replace_counters(SearchReplaceClass::TokenBound),
        SearchReplaceCounters {
            calls: 2,
            stale: 1,
            false_reject: 1,
            ..SearchReplaceCounters::default()
        },
        "a missing token is not a search_replace fault class"
    );

    fs::remove_dir_all(&vault.root).ok();
}

/// The bounded token vocabulary.
#[test]
fn the_fault_and_class_tokens_are_bounded() {
    assert_eq!(SearchReplaceClass::TokenBound.token(), "token_bound");
    assert_eq!(SearchReplaceClass::AnchorOnly.token(), "anchor_only");
    assert_eq!(
        [
            SearchReplaceFault::AnchorMiss,
            SearchReplaceFault::Ambiguity,
            SearchReplaceFault::Stale,
            SearchReplaceFault::FalseReject,
        ]
        .map(SearchReplaceFault::token),
        ["anchor_miss", "ambiguity", "stale", "false_reject"]
    );
}
