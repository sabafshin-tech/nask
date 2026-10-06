// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Reviewable serializer goldens: the canonical
//! [`Document::to_markdown()`] output snapshotted per fixture class —
//! frontmatter shapes, GFM tables, and `<details>` fold blocks — so the
//! canonical-serialize surface becomes diff-visible in PRs instead of
//! being guarded only by assertions inside parse/edit tests.
//!
//! Round-trip contract: a document parsed from text
//! reconstructs byte-for-byte via [`Document::to_markdown()`] when the
//! frontmatter mapping is unmodified. The snapshots below LOCK that
//! canonical shape — any drift (delimiter, blank line, block layout) is
//! a deliberate, PR-visible change.
//!
//! Review workflow (insta 1.48):
//! ```sh
//! cargo insta test --review   # interactive; non-TTY accepts/rejects
//! cargo insta accept          # promote .snap.new -> .snap
//! ```
//!
//! CI check mode: set `CI=true` so a snapshot mismatch FAILS instead of
//! writing `.snap.new` files:
//! ```sh
//! CI=true cargo test -p nask-core --test insta_serialize_goldens
//! ```
#![expect(
    clippy::expect_used,
    reason = "tests exercise parse/round-trip assertions and expect freely"
)]

use nask_core::parse::Document;

/// Frontmatter shape: dense canonical frontmatter with a typed vault
/// doc header, then a short body. Round-trips byte-identically.
#[test]
fn serialize_frontmatter_shape() {
    let source = r"---
type: doc
title: Inventory of the East Wing
status: active
tags: [logistics, rooms, custodial]
owner: main
supersedes: NASK-0000
---

# East Wing Inventory

Counts from the quarterly sweep on 2026-09-01.
";
    let doc = Document::parse(source).expect("frontmatter doc parses");
    let out = doc.to_markdown();
    assert_eq!(
        out, source,
        "canonical serialization of an unmodified document must be byte-stable"
    );
    insta::assert_snapshot!("serialize_frontmatter_shape", out);
}

/// Table fixture class: a GFM pipe table (header, separator, bodies)
/// serialized through the canonical path.
#[test]
fn serialize_table_document() {
    let source = r"---
type: doc
title: Room Capacities
---

# Room Capacities

| Room | Seats | Projector |
| ---- | ----- | --------- |
| A-101 | 24 | yes |
| B-204 | 12 | no |
| C-310 | 48 | yes |
";
    let doc = Document::parse(source).expect("table doc parses");
    let out = doc.to_markdown();
    assert_eq!(
        out, source,
        "table document must round-trip byte-identically"
    );
    insta::assert_snapshot!("serialize_table_document", out);
}

/// Fold/details fixture class: a collapsible `<details>` block with a
/// `<summary>`, in nask's raw-HTML details shape.
#[test]
fn serialize_details_fold_document() {
    let source = r"---
type: doc
title: Maintenance Log
---

# Maintenance Log

<details><summary>2026-08 lift inspection</summary>

- Hydraulics checked and topped up.
- Safety latch replaced.

</details>

Follow-up due 2026-10-01.
";
    let doc = Document::parse(source).expect("details doc parses");
    let out = doc.to_markdown();
    assert_eq!(
        out, source,
        "details/fold document must round-trip byte-identically"
    );
    insta::assert_snapshot!("serialize_details_fold_document", out);
}
