// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! nask-core — the single source of truth for Nask.
//!
//! Architecture rule: ALL domain logic lives here. The CLI and MCP server
//! are thin frontends over this crate — every CLI subcommand maps 1:1 to an
//! MCP tool and vice versa. Parity is enforced by tests, not convention.

/// The crate version, from `CARGO_PKG_VERSION`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// Module summaries live in each module file's `//!` docs (they are the
// canonical module documentation). IMPORTANT: do NOT add `///` doc comments to
// the `pub mod` declarations here — rustdoc merges them with the `//!` docs
// and resolves intra-doc links at this (crate-root) scope, which breaks
// every module-internal link ("no item named X in scope").

pub mod archive;
pub mod author;
pub mod close_guard;
pub mod codeblock;
pub mod comment;
pub mod config;
pub mod config_edit;
pub mod conformance;
pub mod conservation;
pub mod details;
pub mod doc;
pub mod doc_sections;
pub mod doctor;
pub mod edit_batch;
pub mod edit_ops;
pub mod editor;
pub mod element_ops;
pub mod fmt;
pub mod fold;
pub mod git_links;
pub mod graph;
pub mod guide;
pub mod heading;
pub mod hierarchy;
pub mod hygiene;
pub mod ids;
pub mod index;
pub mod issue;
pub mod line_edit;
pub mod line_safety;
pub mod link_form;
pub mod links;
pub mod lint;
pub mod lint_block;
pub mod mutation;
pub mod oslc;
pub mod params;
pub mod parse;
pub mod query;
pub mod readiness;
pub mod reindex;
pub mod resources;
pub mod schema;
pub(crate) mod storage;
pub mod subtask;
pub mod target;
pub mod telemetry;
pub mod template;
#[doc(hidden)]
pub mod test_support;
pub mod tool_filter;
pub mod unified;
pub mod validate;
pub mod vault;
pub(crate) mod walk;
pub mod warning;
pub mod workflow;
