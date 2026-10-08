// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The unified `list` result: ONE kind-discriminated union over the two
//! corpora. The per-row shapes ([`DocSummary`],
//! [`UnimportedDocSummary`], [`DocListError`], [`IssueSummary`]) live in
//! the corpus modules; the union owns only the tool-level envelope.

use serde::Serialize;

use crate::doc::{DocListError, DocSummary, UnimportedDocSummary};
use crate::issue::IssueSummary;

/// The result of the unified `list` tool: a kind-discriminated union —
/// the `kind` tag names the listing, the variant carries that listing's
/// rows (the doc arm plus the per-file-resilient annexes, omitted when
/// empty; the issue arm and the ready arm the full issue summaries).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ListResult {
    /// Doc listing (kind: doc).
    Doc {
        /// Nask docs, sorted by path, after the limit/offset window.
        docs: Vec<DocSummary>,
        /// Parsed docs that are not nask docs (ephemeral index-only
        /// ids); listed only without a `doc_type` filter; omitted when
        /// empty.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unimported: Vec<UnimportedDocSummary>,
        /// Unparseable or unreadable files (path + reason) — the
        /// listing continues past them; omitted when empty.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        errors: Vec<DocListError>,
    },
    /// Issue listing (kind: issue).
    Issue {
        /// The issues (filtered, sorted, after the limit/offset
        /// window).
        issues: Vec<IssueSummary>,
    },
    /// Ready listing (kind: ready): the derived subset of the issues
    /// with no open blockers, filtered, sorted, and windowed like the
    /// issue listing.
    Ready {
        /// The ready issues, after the limit/offset window.
        issues: Vec<IssueSummary>,
    },
}
