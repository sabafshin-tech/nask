// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The unified `list` result: the [`ListResult`] envelope pairs the
//! kind-tagged [`ListBody`] union over the two corpora with the shared
//! [`PageInfo`] window. The per-row shapes ([`DocSummary`],
//! [`UnimportedDocSummary`], [`DocListError`], [`IssueSummary`]) live in
//! the corpus modules; the body owns the kind-tagged rows and the
//! envelope only the tool-level page facts.

use serde::Serialize;

use crate::doc::{DocListError, DocSummary, UnimportedDocSummary};
use crate::issue::IssueSummary;

/// The applied window and the pre-window row count of a paginated
/// listing: at most `limit` rows after skipping `offset`, out of `total`
/// matching rows before the window. A listing has a continuation when
/// `offset + rows.len() < total`; the next window starts at
/// `offset + rows.len()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct PageInfo {
    /// The applied window: at most `limit` rows after skipping `offset`.
    pub limit: usize,
    /// The number of leading rows the window skipped.
    pub offset: usize,
    /// The row count before the window.
    pub total: usize,
}

impl PageInfo {
    /// Build the page facts for a windowed listing.
    #[must_use]
    pub const fn new(limit: usize, offset: usize, total: usize) -> Self {
        Self {
            limit,
            offset,
            total,
        }
    }

    /// The next window's offset when rows remain beyond the returned
    /// page, derived from `offset + rows.len() < total`; `None` when the
    /// returned rows reach the end of the listing.
    #[must_use]
    pub const fn next_offset(&self, returned: usize) -> Option<usize> {
        let next = self.offset.saturating_add(returned);
        if next < self.total { Some(next) } else { None }
    }
}

/// The result of the unified `list` tool: the kind-tagged listing body
/// beside the applied pagination window. On the wire the `kind` tag and
/// the row fields sit beside `limit`, `offset`, and `total`.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ListResult {
    /// The kind-tagged listing rows.
    #[serde(flatten)]
    pub body: ListBody,
    /// The applied window and the pre-window total — carried once for
    /// every kind.
    #[serde(flatten)]
    pub page: PageInfo,
}

/// The kind-tagged body of the unified `list` result.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ListBody {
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
