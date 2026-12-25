// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! MCP tool domain modules: the former monolithic
//! `#[tool_router]` impl block in `lib.rs`, relocated verbatim into
//! per-domain modules following the sanctioned rmcp multi-router pattern.
//! Each module exposes one `#[tool_router(router = ..., vis = "pub(crate)")]`
//! inherent impl on [`crate::NaskServer`]; the routers are merged by the
//! combiner at the crate root (`NaskServer::tool_router()`), whose
//! alphabetical `list_all()` keeps the wire surface identical to the
//! golden snapshots.

pub(crate) mod config;
pub(crate) mod delete;
pub(crate) mod docs;
pub(crate) mod elements;
pub(crate) mod issues;
pub(crate) mod listing;
pub(crate) mod meta;
pub(crate) mod prompts;
pub(crate) mod query;
pub(crate) mod resource;

use rmcp::ErrorData as McpError;
use rmcp::handler::server::tool::IntoCallToolResult;
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock};

/// The bounded artifact warnings of a just-written file, from the cheap
/// set (schema, conformance, and markdown rules; no graph) — the
/// payload half of a create/import write. Best-effort: an unreadable
/// file yields an empty set.
pub(crate) fn file_warnings(
    vault: &nask_core::vault::Vault,
    path: &std::path::Path,
) -> nask_core::warning::BoundedWarnings {
    let Ok(text) = std::fs::read_to_string(path) else {
        return nask_core::warning::BoundedWarnings::default();
    };
    nask_core::warning::BoundedWarnings::new(nask_core::warning::cheap_warnings(vault, path, &text))
}

/// The ONE tool-level error envelope of the MCP surface: every
/// tool-level failure renders as the `{applied: false, error, ...}` JSON
/// shape — never prose. (The `edit` tool uses the richer seam-local
/// constructor in `tools::docs`, which additionally carries per-op
/// verdicts and the snapshot version; the shared helper covers every
/// other tool — reads, listings, searches, the meta/health pair, and
/// the issue/doc mutation family — whose failures carry no verdict
/// table.) Serialization of this shape cannot fail (plain fields only).
pub(crate) fn tool_rejection(error: impl std::fmt::Display) -> String {
    serde_json::to_string(&nask_core::unified::UnifiedEditRejection {
        applied: false,
        error: error.to_string(),
        ops: Vec::new(),
        version: None,
        class: None,
    })
    .unwrap_or_else(|_| {
        "{\"applied\":false,\"error\":\"internal: rejection serialization failed\"}".to_string()
    })
}

/// The typed tool-error channel at the rmcp boundary: a
/// domain failure is a named arm that FEEDS the ONE envelope — the
/// `{applied: false, error, ...}` JSON renders as `isError=true` text
/// content on the tool channel — and an infrastructure failure is the
/// protocol-level rmcp error. The domain arm's wire bytes are fixed
/// (`tool_rejection` composes the text; this enum only carries it), so
/// no envelope bypass exists: there is no String arm to route around
/// it.
#[derive(Debug)]
pub(crate) enum ToolError {
    /// A domain failure the agent must see. The text is the ONE-envelope
    /// JSON by construction (`ToolError::rejection`), never prose.
    Envelope(String),
    /// A committed-but-incomplete mutation: the result renders as
    /// `isError` with its structured payload — never the `applied:false`
    /// envelope, which would claim the mutation was not applied.
    Committed(Box<CallToolResult>),
    /// An infrastructure failure: the protocol-level error channel
    /// (rmcp v3: `Err(McpError)` is reserved for protocol errors —
    /// domain failures never take this arm).
    Protocol(McpError),
}

impl ToolError {
    /// The domain arm: wrap any displayable failure in the ONE envelope.
    pub(crate) fn rejection(error: impl std::fmt::Display) -> Self {
        Self::Envelope(crate::tools::tool_rejection(error))
    }

    /// The domain arm for an already-composed envelope (e.g. a
    /// pre-assembled rejection a helper returns).
    pub(crate) const fn envelope(text: String) -> Self {
        Self::Envelope(text)
    }
}

/// The join-error mapping for a bridged blocking task: a panic or
/// cancellation inside the blocking pool is an infrastructure failure —
/// the protocol-level channel, never the tool envelope (the same
/// mapping the `git links` bridge sites carry). `what` names the
/// bridged operation for the readable message.
pub(crate) fn blocking_join_error(what: &str, join: &tokio::task::JoinError) -> ToolError {
    ToolError::Protocol(McpError::internal_error(
        format!("{what} task failed: {join}"),
        None,
    ))
}

/// A committed mutation that completed with findings the caller must act
/// on: the result rides `isError` so it is surfaced, and its structured
/// content is the ordinary tool payload — never the rejection envelope,
/// which would claim the mutation was not applied.
pub(crate) fn committed_with_findings(notice: &str, payload: serde_json::Value) -> CallToolResult {
    let mut result = CallToolResult::structured_error(payload);
    result.content = vec![ContentBlock::text(notice.to_string())];
    result
}

/// A move that failed after its first write: the structured payload is the
/// typed partial report (both paths, completed phases, retry token), the
/// text is the self-contained notice. Never the rejection envelope.
pub(crate) fn partial_move_result(
    vault: &nask_core::vault::Vault,
    partial: &nask_core::doc::PartialMove,
) -> CallToolResult {
    let payload = serde_json::to_value(partial.report()).unwrap_or_else(|error| {
        serde_json::json!({
            "committed": true,
            "complete": false,
            "from": nask_core::graph::vault_relative_path(vault, &partial.from),
            "to": nask_core::graph::vault_relative_path(vault, &partial.to),
            "error": partial.cause.to_string(),
            "serialization_error": error.to_string(),
        })
    });
    committed_with_findings(&partial.notice(), payload)
}

impl IntoCallToolResult for ToolError {
    fn into_call_tool_result(self) -> Result<CallToolResponse, McpError> {
        match self {
            // Domain failure: the envelope as isError=true text content.
            // The rmcp Result wrapper re-asserts `is_error` on the
            // returned Complete response; setting it here keeps the arm
            // self-contained.
            Self::Envelope(text) => {
                let result = CallToolResult::error(vec![ContentBlock::text(text)]);
                Ok(result.into())
            }
            // Committed-but-incomplete: the result is its own payload —
            // `isError` is already set by its constructor.
            Self::Committed(result) => Ok((*result).into()),
            // Infrastructure failure: the protocol error channel.
            Self::Protocol(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tool_error_tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths; module-level exemption per rust-guidelines §Lints"
    )]
    use super::{ToolError, tool_rejection};
    use rmcp::ErrorData as McpError;
    use rmcp::handler::server::tool::IntoCallToolResult;

    #[test]
    fn domain_arm_renders_the_envelope_as_is_error_text() {
        let response = ToolError::rejection("issue not found: NASK-nope")
            .into_call_tool_result()
            .expect("the domain arm is a Complete result, never a protocol error");
        let rmcp::model::CallToolResponse::Complete(result) = response else {
            panic!("expected a Complete tool response");
        };
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.content.len(), 1);
        let text = match &result.content[0] {
            rmcp::model::ContentBlock::Text(text) => text.text.clone(),
            other => panic!("expected text content, got {other:?}"),
        };
        assert_eq!(text, tool_rejection("issue not found: NASK-nope"));
        let parsed: serde_json::Value = serde_json::from_str(&text)
            .expect("the envelope arm carries the ONE-envelope JSON, never prose");
        assert_eq!(parsed["applied"], serde_json::Value::Bool(false));
        assert_eq!(
            parsed["error"],
            serde_json::Value::String("issue not found: NASK-nope".to_string())
        );
    }

    #[test]
    fn protocol_arm_is_the_rmcp_error_channel() {
        let outcome = ToolError::Protocol(McpError::internal_error(
            "infrastructure failure probe",
            None,
        ))
        .into_call_tool_result();
        let error = outcome.expect_err("the protocol arm must stay a protocol error");
        assert!(error.message.contains("infrastructure failure probe"));
    }
}
