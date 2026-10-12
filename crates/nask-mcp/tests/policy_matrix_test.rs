// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The policy-matrix partition guard.
//!
//! The per-class matrix (`nask_api::policy`) is the single source of truth
//! for the mutation-freshness classes; this guard binds it to the
//! LIVE registries:
//!
//! - every router tool (`NaskServer::tool_router().list_all()`) is a
//!   [`nask_api::MCP_POLICY`] row or the guard fails;
//! - every CLI leaf (`nask::command_tree()`) is a
//!   [`nask_api::CLI_POLICY`] row or the guard fails;
//! - every `edit` operation (the live schema's `ElementOp` discriminator
//!   set plus the coordinate splices and `search_replace`) is an
//!   [`nask_api::EDIT_OP_POLICY`] row or the guard fails;
//! - every row's class matches the surface's actual wiring: the
//!   expect-version field, the anchor-only opt-out field, and on the MCP
//!   side the registry's own `read_only_hint` (the `mutates` data);
//! - every `PARITY` pair (CLI leaf ↔ MCP tool) carries the same class.
//!
//! A new mutating tool or CLI path without a policy row therefore FAILS
//! here instead of silently passing — the deliberate-missing-row probe at
//! the bottom of this file proves the failure mode stays live.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
#![expect(
    clippy::panic,
    reason = "the minimal-payload helper panics on an unknown op tag by design"
)]

use std::collections::BTreeSet;

use nask_api::policy::{
    CLI_OP_LINKS, CLI_POLICY, EDIT_OP_POLICY, MCP_POLICY, MODE_DEPENDENT_SPLITS, PolicyClass,
    PolicyDrift, PolicyDriftKind, PolicySurface, SurfaceWiring, check_cli_link, check_partition,
    check_row_class, check_wiring, edit_op_class,
};
use nask_mcp::NaskServer;
use rmcp::model::Tool;
use serde_json::Value;

/// Every policy drift across all three registries, or empty when the
/// matrix partitions them exactly.
fn live_drifts() -> Vec<PolicyDrift> {
    let mut drifts = Vec::new();
    drifts.extend(mcp_drifts(&mc_tools()));
    drifts.extend(cli_drifts());
    drifts.extend(pair_drifts());
    drifts.extend(edit_op_drifts());
    drifts
}

/// The live MCP registry.
fn mc_tools() -> Vec<Tool> {
    NaskServer::tool_router().list_all()
}

/// Partition + wiring drifts for the MCP registry.
fn mcp_drifts(tools: &[Tool]) -> Vec<PolicyDrift> {
    let live: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
    let mut drifts = check_partition(PolicySurface::Mcp, MCP_POLICY, &live);
    for tool in tools {
        let Some(row) = MCP_POLICY
            .iter()
            .find(|row| row.surface == tool.name.as_ref())
        else {
            continue; // already reported by the partition check
        };
        let schema = serde_json::to_value(&tool.input_schema).expect("input schema serializes");
        let wiring = SurfaceWiring {
            exposes_expect_version: schema_has_property(&schema, "expect_version"),
            exposes_anchor_only: schema_has_property(&schema, "anchor_only"),
            mutates: Some(
                !tool
                    .annotations
                    .as_ref()
                    .and_then(|annotations| annotations.read_only_hint)
                    .unwrap_or(false),
            ),
        };
        drifts.extend(check_wiring(tool.name.as_ref(), row.class, wiring));
    }
    drifts
}

/// Whether the serialized input schema exposes a field anywhere: a
/// top-level property, or a property of a `$defs` sub-schema (the `edit`
/// tool nests its op payloads — `anchor_only` lives on
/// `$defs/SearchReplaceArgs`). Exposure, not requiredness: the wire
/// shape makes the field itself optional.
fn schema_has_property(schema: &Value, property: &str) -> bool {
    match schema {
        Value::Object(object) => {
            if let Some(properties) = object.get("properties").and_then(Value::as_object)
                && properties.contains_key(property)
            {
                return true;
            }
            object
                .values()
                .any(|value| schema_has_property(value, property))
        }
        Value::Array(items) => items.iter().any(|item| schema_has_property(item, property)),
        _ => false,
    }
}

/// Partition + wiring drifts for the clap tree.
fn cli_drifts() -> Vec<PolicyDrift> {
    let paths: Vec<Vec<String>> = nask::command_tree();
    let live: Vec<String> = paths.iter().map(|path| path.join("/")).collect();
    let mut drifts = check_partition(PolicySurface::Cli, CLI_POLICY, &live);
    for path in &paths {
        let name = path.join("/");
        let Some(row) = CLI_POLICY.iter().find(|row| row.surface == name) else {
            continue;
        };
        let refs: Vec<&str> = path.iter().map(String::as_str).collect();
        let Some(surface) = nask::command_arg_surface(&refs) else {
            drifts.push(PolicyDrift {
                surface: name,
                kind: PolicyDriftKind::WiringMismatch,
                detail: "the live clap tree leaf did not resolve to an argument surface"
                    .to_string(),
            });
            continue;
        };
        let flags: BTreeSet<&str> = surface
            .flags
            .iter()
            .map(|flag| flag.name.as_str())
            .collect();
        let wiring = SurfaceWiring {
            exposes_expect_version: flags.contains("--expect-version"),
            exposes_anchor_only: flags.contains("--anchor-only"),
            // The CLI carries no mutability annotation: the matrix row is
            // the data (RV1), so there is nothing to cross-check here.
            mutates: None,
        };
        drifts.extend(check_wiring(&name, row.class, wiring));
    }
    drifts
}

/// Class-equality drifts for every `PARITY` pair.
fn pair_drifts() -> Vec<PolicyDrift> {
    let mut drifts = Vec::new();
    for (path, tool) in nask_mcp::PARITY {
        let cli_name = path.join("/");
        let cli_class = CLI_POLICY
            .iter()
            .find(|row| row.surface == cli_name)
            .map(|row| row.class);
        let tool_class = MCP_POLICY
            .iter()
            .find(|row| row.surface == *tool)
            .map(|row| row.class);
        if cli_class != tool_class {
            drifts.push(PolicyDrift {
                surface: format!("{cli_name} <-> {tool}"),
                kind: PolicyDriftKind::PairMismatch,
                detail: format!(
                    "the PARITY pair carries different policy classes: CLI {cli_name} = \
                     {cli_class:?}, MCP {tool} = {tool_class:?}"
                ),
            });
        }
    }
    drifts
}

/// Partition + guard-class drifts for the edit operation table.
///
/// ROW-DRIVEN: every element-op row's class is compared
/// against the op's live runtime `guard_class()` — the expected class
/// comes from [`edit_op_class`] (the matrix), never from a literal list in
/// this test, so a falsified row fails. Mode-dependent rows are checked
/// through [`MODE_DEPENDENT_SPLITS`] per form. The structural rows carry
/// their guard classes, and the porcelain leaves are bound to their op
/// rows through [`CLI_OP_LINKS`].
#[expect(
    clippy::too_many_lines,
    reason = "the op partition, its row comparison, the structural rows, and the porcelain links are one audit narrative"
)]
fn edit_op_drifts() -> Vec<PolicyDrift> {
    let schema = edit_schema();
    let mut live: BTreeSet<String> = element_op_tags(&schema);
    live.extend(
        [
            "splice:insert",
            "splice:update",
            "splice:replace",
            "splice:delete",
            "search_replace",
        ]
        .into_iter()
        .map(str::to_string),
    );
    let live: Vec<String> = live.into_iter().collect();
    let mut drifts = check_partition(PolicySurface::EditOp, EDIT_OP_POLICY, &live);

    // ROW-DRIVEN value equality: for every live element op, the runtime
    // class must equal the class the MATRIX ROW declares. The row class
    // is the only expected value in this loop.
    for tag in element_op_tags(&schema) {
        let Some(row_class) = edit_op_class(&tag) else {
            continue; // already reported by the partition check
        };
        match row_class {
            PolicyClass::ModeDependent => {
                // The row's per-form classes are data; each form's
                // payload must produce the declared class. A
                // mode-dependent row with no declared split is itself a
                // drift (the split would otherwise go unchecked).
                let mut checked = false;
                for split in MODE_DEPENDENT_SPLITS
                    .iter()
                    .filter(|split| split.tag == tag)
                {
                    checked = true;
                    let payload = mode_split_payload(split);
                    drifts.extend(check_op_guard_row(
                        &tag,
                        payload,
                        split.class,
                        Some(split.form),
                    ));
                }
                if !checked {
                    drifts.push(PolicyDrift {
                        surface: tag.clone(),
                        kind: PolicyDriftKind::WiringMismatch,
                        detail:
                            "the row is ModeDependent but declares no MODE_DEPENDENT_SPLITS forms"
                                .to_string(),
                    });
                }
            }
            declared => {
                let payload = minimal_payload(&tag);
                drifts.extend(check_op_guard_row(&tag, payload, declared, None));
            }
        }
    }
    // The reverse split check: a declared split whose row is not
    // ModeDependent is stale data.
    for split in MODE_DEPENDENT_SPLITS {
        if edit_op_class(split.tag) != Some(PolicyClass::ModeDependent) {
            drifts.push(PolicyDrift {
                surface: format!("{} [{}]", split.tag, split.form),
                kind: PolicyDriftKind::WiringMismatch,
                detail: "the split is declared but its op row is not ModeDependent".to_string(),
            });
        }
    }

    // The structural rows: the four coordinate splices carry the
    // ledger's `Mandatory` class (their runtime behaviour is the splice
    // gate, covered by the transport-equivalence policy matrix), and
    // `search_replace` carries the anchored-replace class — its default
    // class is mandatory, its opt-out is the exposed field the wiring
    // probe asserts.
    for tag in [
        "splice:insert",
        "splice:update",
        "splice:replace",
        "splice:delete",
    ] {
        let Some(row_class) = edit_op_class(tag) else {
            continue;
        };
        drifts.extend(check_row_class(tag, row_class, PolicyClass::Mandatory));
    }
    if let Some(row_class) = edit_op_class("search_replace") {
        drifts.extend(check_row_class(
            "search_replace",
            row_class,
            PolicyClass::AnchoredReplace,
        ));
    }

    // The porcelain → op links — a CLI leaf's class must equal the op
    // row it desugars to.
    for link in CLI_OP_LINKS {
        let cli_class = CLI_POLICY
            .iter()
            .find(|row| row.surface == link.cli)
            .map(|row| row.class);
        let op_class = edit_op_class(link.op);
        match (cli_class, op_class) {
            (Some(cli_class), Some(op_class)) => {
                drifts.extend(check_cli_link(link, cli_class, op_class));
            }
            (None, _) => drifts.push(PolicyDrift {
                surface: link.cli.to_string(),
                kind: PolicyDriftKind::MissingRow,
                detail: "the linked porcelain leaf has no CLI policy row".to_string(),
            }),
            (_, None) => drifts.push(PolicyDrift {
                surface: link.op.to_string(),
                kind: PolicyDriftKind::MissingRow,
                detail: "the linked porcelain leaf names an op with no op row".to_string(),
            }),
        }
    }
    drifts
}

/// The payload for one mode-dependent form, discriminated by the form
/// label the split declares.
fn mode_split_payload(split: &nask_api::policy::ModeSplit) -> Value {
    match (split.tag, split.form) {
        ("codeblock_add", form) if form.contains("append") => {
            serde_json::json!({"op": "codeblock_add", "content": "x"})
        }
        ("codeblock_add", _) => {
            serde_json::json!({"op": "codeblock_add", "content": "x", "index": 1})
        }
        ("details_add", form) if form.contains("append") => {
            serde_json::json!({"op": "details_add", "summary": "s", "content": "x"})
        }
        ("details_add", _) => {
            serde_json::json!({"op": "details_add", "summary": "s", "content": "x", "index": 1})
        }
        ("line_insert", form) if form.contains("anchored") => {
            serde_json::json!({"op": "line_insert", "content": "x", "anchor": "a"})
        }
        ("line_insert", _) => serde_json::json!({"op": "line_insert", "content": "x", "line": 1}),
        (tag, form) => panic!("no payload for mode split {tag} [{form}]"),
    }
}

/// Assert one element-op payload's runtime guard class equals the class
/// the MATRIX ROW (or one of its declared mode splits) carries.
fn check_op_guard_row(
    tag: &str,
    payload: Value,
    expected: PolicyClass,
    form: Option<&str>,
) -> Vec<PolicyDrift> {
    let op: nask_core::element_ops::ElementOp =
        serde_json::from_value(payload).expect("the payload deserializes as an ElementOp");
    let actual = PolicyClass::of_guard(op.guard_class());
    let surface = form.map_or_else(|| tag.to_string(), |form| format!("{tag} [{form}]"));
    check_row_class(&surface, expected, actual)
}

/// The live `edit` tool input schema.
fn edit_schema() -> Value {
    let tool = mc_tools()
        .into_iter()
        .find(|tool| tool.name.as_ref() == "edit")
        .expect("the edit tool is registered");
    serde_json::to_value(&tool.input_schema).expect("edit input schema serializes")
}

/// The set of `ElementOp` discriminator tags from the live schema.
fn element_op_tags(schema: &Value) -> BTreeSet<String> {
    schema
        .pointer("/$defs/ElementOp/oneOf")
        .and_then(Value::as_array)
        .expect("the ElementOp oneOf is present")
        .iter()
        .filter_map(|variant| variant.pointer("/properties/op/const"))
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// A minimal payload that deserializes as the given element op.
fn minimal_payload(tag: &str) -> Value {
    let index_payload = serde_json::json!({"index": 1});
    let target_payload = serde_json::json!({"target": "t"});
    let content_payload = serde_json::json!({"content": "c"});
    let empty_payload = serde_json::json!({});
    let extra: Value = match tag {
        "frontmatter_set" => serde_json::json!({"field": "x", "value": "y"}),
        "frontmatter_set_json" => serde_json::json!({"json": "{}"}),
        "frontmatter_remove" => serde_json::json!({"field": "x"}),
        "category_set" => serde_json::json!({"category": "c"}),
        "link_add" => serde_json::json!({"label": "l", "uri": "https://example.com"}),
        "link_edit" | "link_remove" | "wikilink_edit" | "wikilink_remove" | "codeblock_edit"
        | "codeblock_remove" | "details_edit" | "details_remove" => index_payload,
        "wikilink_add" | "supersedes_add" | "supersedes_remove" | "deps_add" | "deps_remove" => {
            target_payload
        }
        "section_add" => serde_json::json!({"content": "c"}),
        "section_move" | "section_delete" | "related_add" | "related_remove" | "line_remove" => {
            empty_payload
        }
        "table_insert_row" => serde_json::json!({"row": ["a"], "path": []}),
        "table_insert_column" => serde_json::json!({"header": "h", "path": []}),
        "item_add" => serde_json::json!({"item": "i", "path": []}),
        "callout_add" => serde_json::json!({"kind": "NOTE", "text": "t", "path": []}),
        "comment_add" => serde_json::json!({"body": "b"}),
        "comment_update" => serde_json::json!({"comment_id": "c1", "body": "b"}),
        "line_replace" => content_payload,
        other => panic!("no minimal payload for element op {other}"),
    };
    let mut object = extra.as_object().expect("object").clone();
    object.insert("op".to_string(), Value::String(tag.to_string()));
    Value::Object(object)
}

// ---------------------------------------------------------------------------
// The guard
// ---------------------------------------------------------------------------

/// The partition guard: the live registries and the matrix must agree
/// exactly — every surface rowed, every row wired to its class.
#[test]
fn policy_matrix_partitions_the_live_registries() {
    let drifts = live_drifts();
    assert!(
        drifts.is_empty(),
        "the policy matrix drifted from the live registries ({} drift(s)):\n{}",
        drifts.len(),
        drifts
            .iter()
            .map(PolicyDrift::render)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The deliberate-missing-row probe: dropping any one live surface from
/// the matrix must fail the partition with a `MissingRow` drift naming
/// it — so a new mutating tool or path can never pass the guard
/// silently.
#[test]
fn a_deliberately_dropped_row_fails_the_partition() {
    let live: Vec<String> = mc_tools()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    for dropped in &live {
        let pruned: Vec<nask_api::PolicyRow> = MCP_POLICY
            .iter()
            .copied()
            .filter(|row| row.surface != dropped)
            .collect();
        let drifts = check_partition(PolicySurface::Mcp, &pruned, &live);
        assert!(
            drifts.iter().any(|drift| drift.surface == *dropped
                && drift.kind == PolicyDriftKind::MissingRow),
            "dropping {dropped} from the matrix must fail the guard: {drifts:?}"
        );
    }

    // The same probe for the CLI and op partitions: the guard's failure
    // mode covers every registry family, not only the MCP tools.
    let cli_live: Vec<String> = nask::command_tree()
        .iter()
        .map(|path| path.join("/"))
        .collect();
    let pruned: Vec<nask_api::PolicyRow> = CLI_POLICY
        .iter()
        .copied()
        .filter(|row| row.surface != "edit")
        .collect();
    assert!(
        check_partition(PolicySurface::Cli, &pruned, &cli_live)
            .iter()
            .any(|drift| drift.surface == "edit" && drift.kind == PolicyDriftKind::MissingRow),
        "dropping the CLI edit row must fail the guard"
    );
    assert_eq!(
        edit_op_class("comment_add"),
        None,
        "the retired comment-write ops are not edit-wire rows"
    );
    assert_eq!(
        edit_op_class("related_add"),
        Some(PolicyClass::OptionalHonoured),
        "the op table resolves through the same surface vocabulary"
    );
}

/// The wiring probe at the live boundary: a row given a class whose
/// exposure contradicts the surface must fail — the `edit` tool without
/// its anchor-only field, a tokenless surface under a `Mandatory` row,
/// and a mutating surface under a `ReadOnly` row.
#[test]
fn deliberately_mismatched_wiring_fails_the_guard() {
    let tools = mc_tools();
    let edit = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "edit")
        .expect("edit tool");
    let schema = serde_json::to_value(&edit.input_schema).expect("schema");
    let edit_wiring = SurfaceWiring {
        exposes_expect_version: schema_has_property(&schema, "expect_version"),
        exposes_anchor_only: schema_has_property(&schema, "anchor_only"),
        mutates: Some(true),
    };
    assert!(
        check_wiring("edit", PolicyClass::UnifiedEdit, edit_wiring).is_empty(),
        "the live edit wiring matches its row"
    );
    let no_opt_out = SurfaceWiring {
        exposes_anchor_only: false,
        ..edit_wiring
    };
    assert!(
        check_wiring("edit", PolicyClass::UnifiedEdit, no_opt_out)
            .iter()
            .any(|drift| drift.kind == PolicyDriftKind::WiringMismatch),
        "the live edit surface claims the opt-out; a missing field must drift"
    );
    assert!(
        check_wiring("edit", PolicyClass::ReadOnly, edit_wiring)
            .iter()
            .any(|drift| drift.kind == PolicyDriftKind::WiringMismatch),
        "a mutating edit surface can never sit under a ReadOnly row"
    );
    assert!(
        check_wiring("delete", PolicyClass::ReadOnly, edit_wiring)
            .iter()
            .any(|drift| drift.kind == PolicyDriftKind::WiringMismatch),
        "a deleted-row class change must drift"
    );
}

/// The `doc/rename` requiredness decision, pinned as a test so the
/// deliberate choice cannot silently regress.
///
/// The runtime class of `doc/rename` is MANDATORY (an absent or empty
/// token is the typed `precondition_required` outcome) while its CLI
/// `--expect-version` flag is clap-OPTIONAL and its MCP wire field is
/// optional — because the empty-token convention makes the runtime path
/// the class carrier on both transports. The decision is therefore:
/// requiredness is NEVER the class discriminator; the class binds through
/// the matrix row, held in agreement with the MCP pair by the PARITY
/// check (`doc/rename` ⇄ `doc_rename`, both `Mandatory`).
#[test]
fn the_doc_rename_requiredness_decision_is_pinned() {
    let rename_class = CLI_POLICY
        .iter()
        .find(|row| row.surface == "doc/rename")
        .map(|row| row.class);
    assert_eq!(
        rename_class,
        Some(PolicyClass::Mandatory),
        "doc/rename carries the mandatory lifecycle class"
    );
    let pair_class = nask_mcp::PARITY
        .iter()
        .find(|(path, _)| path.join("/") == "doc/rename")
        .and_then(|(_, tool)| {
            MCP_POLICY
                .iter()
                .find(|row| row.surface == *tool)
                .map(|row| row.class)
        });
    assert_eq!(
        pair_class, rename_class,
        "the doc/rename class binds through its PARITY pair (doc_rename), \
         never through argv requiredness"
    );

    // The argv shape the decision accounts for: the flag exists
    // (presence) but is not clap-required — the runtime empty-token path
    // rejects with the typed class.
    let surface = nask::command_arg_surface(&["doc", "rename"]).expect("the leaf resolves");
    let flag = surface
        .flags
        .iter()
        .find(|flag| flag.name == "--expect-version")
        .expect("the flag is present");
    assert!(
        !flag.required,
        "the argv flag is optional by design (the empty-token convention carries the class)"
    );
}

/// The matrix is the single source of truth for the normative docs: each
/// documented class claim must name the SAME class the matrix row carries
/// — not merely mention a class token somewhere.
///
/// The check parses the docs' class clauses sentence by sentence: every
/// back-ticked op name inside a "token-mandatory" / "token-optional"
/// clause must have a row with that class among its forms (a
/// `ModeDependent` row has both; an `AnchoredReplace` row is mandatory by
/// default with the opt-out). An op named under the wrong class — e.g.
/// `link_edit` in the optional clause — fails.
#[test]
fn the_documented_class_claims_match_the_matrix_rows() {
    // The class claims live on the editing guide (the vault-guide index
    // split the topic out).
    let guide = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../wiki/guide/editing.md"
    ))
    .expect("the editing guide reads");
    let sources = [("vault guide", guide.as_str())];
    let mut checked = 0usize;
    for (name, text) in sources {
        let claims = documented_class_claims(text);
        assert!(
            !claims.is_empty(),
            "{name} carries no parseable class claims — the docs guard would be vacuous"
        );
        for (op, claimed) in &claims {
            let Some(row_class) = edit_op_class(op) else {
                // A named token that is not an edit op (e.g. a class
                // token) is not a class claim this guard can bind.
                continue;
            };
            checked += 1;
            assert!(
                documented_claim_agrees(row_class, *claimed),
                "{name} documents `{op}` as {claimed:?} but the matrix row is {row_class:?}"
            );
        }
    }
    assert!(
        checked >= 15,
        "the docs guard resolved the families' op inventories (resolved {checked})"
    );
    // The guard is not vacuous in the other direction either: a
    // deliberately misclassified claim must fail. Simulate by asserting
    // the parser's agreement function on a known-wrong pair.
    assert!(
        !documented_claim_agrees(PolicyClass::Mandatory, DocumentedClaim::Optional),
        "a Mandatory row under an optional claim is a disagreement"
    );
    assert!(
        !documented_claim_agrees(PolicyClass::OptionalHonoured, DocumentedClaim::Mandatory),
        "an OptionalHonoured row under a mandatory claim is a disagreement"
    );
    assert!(
        documented_claim_agrees(PolicyClass::ModeDependent, DocumentedClaim::Optional)
            && documented_claim_agrees(PolicyClass::ModeDependent, DocumentedClaim::Mandatory),
        "a ModeDependent row satisfies both clauses (each has its form)"
    );
}

/// The class claim of one documented op.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DocumentedClaim {
    /// Named in a token-mandatory clause.
    Mandatory,
    /// Named in a token-optional clause.
    Optional,
}

/// Whether a matrix row's class agrees with a documented claim.
const fn documented_claim_agrees(row_class: PolicyClass, claim: DocumentedClaim) -> bool {
    match claim {
        DocumentedClaim::Mandatory => matches!(
            row_class,
            PolicyClass::Mandatory | PolicyClass::ModeDependent | PolicyClass::AnchoredReplace
        ),
        DocumentedClaim::Optional => {
            matches!(
                row_class,
                PolicyClass::OptionalHonoured | PolicyClass::ModeDependent
            )
        }
    }
}

/// Parse the docs' class clauses into `(op, claim)` pairs.
///
/// The parse is deliberately structural: the paragraph text is normalised
/// and split into sentences (the mandatory and optional clauses are
/// separate sentences inside one paragraph), and every back-ticked
/// `snake_case` token inside a class-claim sentence is collected as a
/// claim.
fn documented_class_claims(text: &str) -> Vec<(String, DocumentedClaim)> {
    let mut claims = Vec::new();
    let normalised = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for sentence in normalised.split(". ") {
        let lower = sentence.to_lowercase();
        let claim = if lower.contains("token-mandatory") || lower.contains("token mandatory") {
            Some(DocumentedClaim::Mandatory)
        } else if lower.contains("token-optional") || lower.contains("token optional") {
            Some(DocumentedClaim::Optional)
        } else {
            None
        };
        let Some(claim) = claim else {
            continue;
        };
        for token in backticked_names(sentence) {
            claims.push((token, claim));
        }
    }
    claims
}

/// Back-ticked `snake_case` identifiers in one sentence (the op-name
/// vocabulary; single-word lifecycle words like `` `delete` `` are not
/// element-op names and are excluded).
fn backticked_names(sentence: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = sentence;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let name = &after[..end];
        if name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
            && name.contains('_')
        {
            names.push(name.to_string());
        }
        rest = &after[end + 1..];
    }
    names
}

/// The matrix is the single source of truth for the normative docs: the
/// class vocabulary the docs carry is the vocabulary the matrix defines.
#[test]
fn the_class_vocabulary_the_docs_carry_is_the_matrix_vocabulary() {
    // The class claims live on the editing guide (the vault-guide index
    // split the topic out).
    let guide = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../wiki/guide/editing.md"
    ))
    .expect("the editing guide reads");
    let sources = [("vault guide", guide.as_str())];
    for token in ["token-mandatory", "token-optional", "anchor-only"] {
        for (name, text) in sources {
            assert!(
                text.to_lowercase().contains(token),
                "{name} carries the class vocabulary token {token:?}"
            );
        }
    }
}
