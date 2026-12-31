// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The per-call content policy of the tool surface: results over a fixed
//! size gate ship a compact, machine-useful summary in the text
//! `content` instead of a second copy of the serialized JSON (the
//! payload always stays in `structuredContent`), and every tool accepts
//! a per-call `full_payload: true` escape hatch that restores the full
//! serialized JSON regardless of size.
//!
//! The mechanism is the shared `CallToolResult` boundary: rmcp's
//! `CallToolResult::structured` writes the serialized payload into both
//! `content` and `structuredContent`, so the gate lives once for every
//! tool rather than per handler. `content` is never
//! absent — the policy is summary-or-JSON, never nothing.
//!
//! The escape hatch is not a capability switch: `tools/list` must not
//! vary per connection, so the argument is declared statically on every
//! composed tool record ([`crate::NaskServer::tool_router`]) and
//! consumed from the raw call arguments at the result boundary. It is
//! therefore uniform across clients and calls: one argument name, one
//! semantics, on every tool.

use rmcp::model::{CallToolResponse, ContentBlock};

/// The per-call escape-hatch argument declared on every tool: `true`
/// returns the full serialized payload in `content` regardless of size.
pub(crate) const FULL_PAYLOAD_ARG: &str = "full_payload";

/// The size gate (in bytes of the serialized payload): results at or
/// below it keep the serialized JSON in `content`; results above it ship
/// the compact summary. Measured shapes behind the value: the small
/// control results (a default `search_replace` edit result ~0.4 KiB)
/// stay verbatim, while the ordinary read/list/write shapes (~2.7 KiB
/// read metadata, ~3 KiB `vault_info` with its workflow and archive
/// block, 4–72 KiB body reads and listings) are gated; a summary costs
/// ~0.3 KiB, so the trade breaks even far below the gate and the chosen
/// value simply keeps the smallest, most frequent results pure JSON.
pub(crate) const CONTENT_SUMMARY_THRESHOLD_BYTES: usize = 2048;

/// Bound on the summary's `keys` pointer list — payloads are structs
/// with a handful of top-level keys; the cap is a safety bound, and when
/// it cuts, the summary says so.
const SUMMARY_MAX_KEYS: usize = 32;

/// The `full_payload` property schema every tool's inputSchema declares.
/// The description interpolates the gate constant, so the documented
/// threshold and the enforced one cannot drift. It stays one short
/// sentence-plus-clause: the property is uniform across every tool, so
/// its text is multiplied by the whole tool list, and the runtime
/// summary carries the fuller explanation.
pub(crate) fn escape_hatch_property() -> serde_json::Value {
    serde_json::json!({
        "type": "boolean",
        "default": false,
        "description": format!(
            "full_payload: true returns the full serialized JSON in content \
             regardless of size; results over {CONTENT_SUMMARY_THRESHOLD_BYTES} bytes \
             otherwise ship a compact summary."
        ),
    })
}

/// Apply the content policy to one completed tool response: a successful
/// result over the gate becomes a summary in `content` unless the caller
/// passed the escape hatch. Error results (`isError: true`) and results
/// without structured content pass through untouched — their text IS the
/// payload channel.
pub(crate) fn apply_content_policy(
    response: CallToolResponse,
    full_payload: bool,
) -> CallToolResponse {
    let CallToolResponse::Complete(mut result) = response else {
        return response;
    };
    if result.is_error == Some(true) {
        return CallToolResponse::Complete(result);
    }
    let Some(payload) = result.structured_content.take() else {
        return CallToolResponse::Complete(result);
    };
    // The `CallToolResult::structured` shape: exactly one text block
    // mirroring the serialized payload. Anything else passes through —
    // the policy never rewrites a text block it cannot vouch for.
    let [ContentBlock::Text(text)] = result.content.as_mut_slice() else {
        result.structured_content = Some(payload);
        return CallToolResponse::Complete(result);
    };
    if !full_payload && text.text.len() > CONTENT_SUMMARY_THRESHOLD_BYTES {
        text.text = render_summary(&payload, text.text.len());
    }
    result.structured_content = Some(payload);
    CallToolResponse::Complete(result)
}

/// The compact summary served in `content` for a gated result: where the
/// payload lives, its byte size, its version token when it carries one,
/// and its top-level keys as pointers into the structured payload.
fn render_summary(payload: &serde_json::Value, bytes: usize) -> String {
    let mut summary = serde_json::Map::new();
    summary.insert("summary".to_string(), serde_json::Value::Bool(true));
    summary.insert(
        "location".to_string(),
        serde_json::Value::String("structuredContent".to_string()),
    );
    summary.insert("bytes".to_string(), serde_json::json!(bytes));
    if let Some(version) = payload.get("version").and_then(serde_json::Value::as_str) {
        summary.insert(
            "version".to_string(),
            serde_json::Value::String(version.to_string()),
        );
    }
    if let Some(object) = payload.as_object() {
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        let truncated = keys.len() > SUMMARY_MAX_KEYS;
        keys.truncate(SUMMARY_MAX_KEYS);
        summary.insert("keys".to_string(), serde_json::json!(keys));
        if truncated {
            summary.insert("keys_truncated".to_string(), serde_json::Value::Bool(true));
        }
    }
    summary.insert(
        "hint".to_string(),
        serde_json::Value::String(format!(
            "call again with {FULL_PAYLOAD_ARG}: true to receive the full serialized JSON in \
             content, or narrow the request — read a line range or section instead of the \
             whole target, or read a single comment by id — to get a smaller payload"
        )),
    );
    serde_json::Value::Object(summary).to_string()
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths; module-level exemption per rust-guidelines §Lints"
    )]
    use super::{
        CONTENT_SUMMARY_THRESHOLD_BYTES, FULL_PAYLOAD_ARG, apply_content_policy,
        escape_hatch_property,
    };
    use rmcp::model::{CallToolResponse, CallToolResult};
    use serde_json::json;

    fn complete(value: serde_json::Value) -> CallToolResponse {
        CallToolResult::structured(value).into()
    }

    fn complete_result(value: serde_json::Value) -> CallToolResult {
        match apply_content_policy(complete(value), false) {
            CallToolResponse::Complete(result) => result,
            other => panic!("expected a complete result, got {other:?}"),
        }
    }

    fn text_of(result: &CallToolResult) -> String {
        match &result.content[0] {
            rmcp::model::ContentBlock::Text(text) => text.text.clone(),
            other => panic!("expected text content, got {other:?}"),
        }
    }

    #[test]
    fn a_large_result_becomes_a_machine_useful_summary() {
        let payload = json!({
            "id": "TEST-1",
            "version": "sha256:abc",
            "lines": vec!["x".repeat(CONTENT_SUMMARY_THRESHOLD_BYTES)],
        });
        let bytes = serde_json::to_string(&payload).expect("serializes").len();
        let result = complete_result(payload.clone());
        // The structured payload is untouched.
        assert_eq!(result.structured_content, Some(payload));
        let summary: serde_json::Value =
            serde_json::from_str(&text_of(&result)).expect("the summary is JSON");
        assert_eq!(summary["summary"], true);
        assert_eq!(summary["location"], "structuredContent");
        assert_eq!(summary["bytes"], bytes);
        assert_eq!(summary["version"], "sha256:abc");
        assert_eq!(summary["keys"], json!(["id", "version", "lines"]));
        assert!(
            summary["hint"]
                .as_str()
                .expect("hint")
                .contains("full_payload")
        );
    }

    #[test]
    fn the_escape_hatch_and_small_results_keep_the_serialized_json() {
        let large = json!({ "lines": vec!["x".repeat(CONTENT_SUMMARY_THRESHOLD_BYTES)] });
        let expected = serde_json::to_string(&large).expect("serializes");
        let result = match apply_content_policy(complete(large.clone()), true) {
            CallToolResponse::Complete(result) => result,
            other => panic!("expected a complete result, got {other:?}"),
        };
        assert_eq!(text_of(&result), expected, "the escape hatch restores");
        assert_eq!(
            result.structured_content,
            Some(large.clone()),
            "…and the payload stays structured"
        );

        // Without the escape hatch the same payload is gated, not dropped.
        let gated = complete_result(large.clone());
        assert_eq!(gated.structured_content, Some(large));
        let summary: serde_json::Value =
            serde_json::from_str(&text_of(&gated)).expect("the summary is JSON");
        assert_eq!(summary["summary"], true);

        let small = json!({ "id": "TEST-1" });
        let result = complete_result(small.clone());
        assert_eq!(
            text_of(&result),
            serde_json::to_string(&small).expect("serializes"),
            "below the gate the serialized JSON stays"
        );
    }

    #[test]
    fn errors_and_unstructured_results_pass_through() {
        let error = CallToolResult::error(vec![rmcp::model::ContentBlock::text("{}")]);
        let response = apply_content_policy(CallToolResponse::Complete(error), false);
        let CallToolResponse::Complete(result) = response else {
            panic!("expected a complete result");
        };
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.structured_content, None);

        let unstructured =
            CallToolResult::success(vec![rmcp::model::ContentBlock::text("x".repeat(10_000))]);
        let response = apply_content_policy(CallToolResponse::Complete(unstructured), false);
        let CallToolResponse::Complete(result) = response else {
            panic!("expected a complete result");
        };
        assert_eq!(
            text_of(&result).len(),
            10_000,
            "no structured payload to gate"
        );
    }

    #[test]
    fn the_declared_property_names_the_argument_and_the_gate() {
        let property = escape_hatch_property();
        assert_eq!(property["type"], "boolean");
        assert_eq!(property["default"], false);
        let description = property["description"].as_str().expect("description");
        assert!(description.contains(FULL_PAYLOAD_ARG));
        assert!(description.contains(&CONTENT_SUMMARY_THRESHOLD_BYTES.to_string()));
    }
}
