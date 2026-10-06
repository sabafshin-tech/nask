// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! nask-api — the shared result/op DTO layer of nask.
//!
//! One definition per wire result: the structs here are serialized by BOTH
//! frontends — the CLI for `--json` output and the MCP server for tool
//! `structuredContent` — so their field names match exactly (parity by
//! construction). The layer also carries the surface metadata tables
//! ([`PARITY`]/[`CLI_ONLY`]/[`MCP_ONLY`] and the [`gating::TOOL_ANNOTATIONS`]
//! registry) that both frontends consume for command/tool gating.
//!
//! Layering contract: this crate sits ABOVE [`nask_core`] (it embeds typed
//! domain values such as `MatchKind` or `FileReport`) and BELOW both
//! frontends. It depends only on serde/schemars plus core — never on rmcp,
//! tokio, clap, or any transport/runtime stack, so a frontend consuming it
//! links none of that machinery. Core itself never depends on nask-api:
//! core does not learn the frontend wire shapes.
//!
//! Tool ARGUMENT structs are deliberately NOT here: the wire input shapes
//! stay local to nask-mcp because several are dual-defined against the CLI
//! flags on purpose. Only the
//! output half of the surface is shared.

#![deny(missing_docs)]

pub mod archive;
pub mod config;
pub mod delete;
pub mod doc;
pub mod doctor;
pub mod fmt;
pub mod gating;
pub mod guides_vocabulary;
pub mod issue;
pub mod list;
pub mod parity;
pub mod policy;
pub mod query;
pub mod resource;
pub mod u1;
pub mod validate;
pub mod vault;
pub mod vocabulary;

// Flat surface: consumers say `nask_api::DocTocResult`, mirroring the
// `nask_mcp::<Type>` paths one-to-one.
pub use archive::*;
pub use config::*;
pub use delete::*;
pub use doc::*;
pub use doctor::*;
pub use fmt::*;
pub use gating::*;
pub use issue::*;
pub use list::*;
pub use parity::*;
pub use policy::*;
pub use query::*;
pub use resource::*;
pub use u1::*;
pub use validate::*;
pub use vault::*;
