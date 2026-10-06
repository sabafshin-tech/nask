// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Resource-fetch result DTO (`resource_get` / `nask resource get`).

use serde::Serialize;

/// Result of `resource_get` (MCP) and `nask resource get --json` (CLI):
/// one served `nask://` resource body plus its caching class.
///
/// The `content` bytes are byte-identical across every read channel —
/// the MCP `resources/read` handler, the `resource_get` tool, and the
/// CLI command all compose the same single-source read dispatch
/// (`nask_core::resources::read_resource_uri`), so there is exactly one
/// serving implementation and resource-incapable clients still get a
/// universal read channel.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ResourceGetResult {
    /// The fetched URI (echoed verbatim).
    pub uri: String,
    /// The resource body — byte-identical to what `resources/read`
    /// serves for the same URI.
    pub content: String,
    /// The `ttlMs` caching hint for this resource class (the caching
    /// decision table: 300,000 ms for static bundled references,
    /// 60,000 ms for vault-derived results). On the MCP path the hint
    /// rides only a 2026-07-28+ protocol negotiation — below that the
    /// field stays `null`, never `0` (the same gate the resource
    /// methods apply). The CLI always carries the values (it speaks the
    /// current semantics; there is no protocol negotiation).
    pub ttl_ms: Option<u64>,
    /// The `cacheScope` for this resource class: `"public"` for static
    /// bundled references, `"private"` for vault-derived results.
    /// Gated exactly like [`Self::ttl_ms`].
    pub cache_scope: Option<String>,
}
