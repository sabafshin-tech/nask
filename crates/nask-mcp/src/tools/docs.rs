// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Document lifecycle tools: create/import/rename and the unified
//! `read`/`edit` surface.
//!
//! The per-view payloads render through the core seam
//! (`nask_core::unified::read_view`); the element listings live in the
//! `tools::elements` module, and the doc listing summary renders in the
//! `tools::listing` module behind the unified `list` tool.

use std::sync::Arc;

use nask_api::{
    DocCreateResult, DocImportFileResult, DocImportResult, DocRenameResult, DocStemCandidate,
    DocStemCollision, DocSummary,
};
use nask_core::{doc, params, unified::UnifiedEditResult, vault::Vault};
use rmcp::{Json, handler::server::wrapper::Parameters, schemars, tool, tool_router};
use serde::Deserialize;

use crate::{NaskServer, field_args};

/// The `edit` response: the unified result's fields at the top level plus,
/// for a delegated category move, the verification report the rename
/// surface also returns. The report is the same object on both transports;
/// it is absent from every other batch.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct EditResultPayload {
    /// The unified edit result, flattened so the payload keeps its shape.
    #[serde(flatten)]
    pub(crate) result: UnifiedEditResult,
    /// The category move's verification report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verification: Option<nask_core::graph::RenameReport>,
}

/// Assemble the `edit` tool's success result. A move that committed with
/// unresolved references is an `isError` carrying the report's notice and
/// the structured payload — never the `applied:false` envelope, which would
/// claim nothing was written.
fn edit_success(
    vault: &Vault,
    result: UnifiedEditResult,
    move_report: Option<(std::path::PathBuf, nask_core::graph::RenameReport)>,
) -> Result<rmcp::model::CallToolResult, crate::tools::ToolError> {
    let notice = move_report
        .as_ref()
        .and_then(|(path, report)| nask_core::graph::move_verification_notice(vault, path, report));
    let payload = EditResultPayload {
        result,
        verification: move_report.map(|(_, report)| report),
    };
    let value = serde_json::to_value(&payload).map_err(|error| {
        crate::tools::ToolError::Protocol(rmcp::ErrorData::internal_error(
            format!("edit result could not be serialized: {error}"),
            None,
        ))
    })?;
    Ok(match notice {
        Some(notice) => crate::tools::committed_with_findings(&notice, value),
        None => rmcp::model::CallToolResult::structured(value),
    })
}

// The `#[tool]`/`#[tool_router]` macros generate a public surface (router
// module + per-tool fns) that cannot carry rustdoc; the MCP-facing doc
// surface is the `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = docs_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// Create a typed doc from its template or an explicit body, optionally
    /// at a named destination.
    #[tool(
        description = "Create a typed doc from its template or an explicit body, optionally at a vault-root-relative path: a value ending in .md names the file, one ending in / names the directory, and ./ names the vault root. Inside the docs tree the file carries frontmatter; outside both content roots it is registered in nask.yaml without frontmatter. The result names the route, the key and any stem ambiguity the create took on. Conformance findings return as bounded warnings, never a failed write. Details: nask://guide/docs.",
        annotations(
            read_only_hint = false,
            idempotent_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn doc_create(
        &self,
        Parameters(args): Parameters<DocCreateArgs>,
    ) -> Result<Json<DocCreateResult>, crate::tools::ToolError> {
        // The create is a mutation: serialize it so two concurrent
        // creates with the same title/type cannot generate the same id
        // and clobber each other.
        let _guard = self.mutation_lock.lock().await;
        let fields = field_args(args.fields.as_ref())?;
        let annotations = crate::tool_annotations_from_router(&self.tool_router);
        let created = doc::create_doc_with_destination(
            &self.vault,
            &args.doc_type,
            &args.title,
            args.body.as_deref(),
            args.category.as_deref(),
            &fields,
            args.path.as_deref(),
            &annotations,
        )
        // ONE envelope on the issue/doc mutation family.
        .map_err(crate::tools::ToolError::rejection)?;
        let mut summary = summarize_doc(
            &self.vault,
            &doc::DocRegister::load(&self.vault),
            &created.doc,
        );
        // The produced artifact's findings ride the payload as bounded
        // structured warnings — the cheap set (schema, conformance,
        // markdown rules), so the agent sees what still needs filling
        // instead of discovering it at validate time.
        summary.set_warnings(crate::tools::file_warnings(&self.vault, &created.doc.path));
        Ok(Json(DocCreateResult {
            doc: summary,
            route: created.route.as_str().to_string(),
            key: created.key,
            collision: created.collision.map(stem_collision),
            collision_error: created.collision_error,
        }))
    }

    /// Unified read of any target, switched by view.
    #[tool(
        description = "Read any vault target by view (full, map, slice, markdown, version, meta, section, table, toc, links, integrity, neighbors, path, overview, commits); get the token from a version-returning view. Details: nask://reference/read.",
        annotations(
            read_only_hint = true,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn read(
        &self,
        Parameters(args): Parameters<ReadArgs>,
    ) -> Result<Json<nask_core::unified::ReadViewResult>, crate::tools::ToolError> {
        let options = nask_core::unified::ReadViewOptions {
            range: args.range,
            all: args.all,
            section: args.section,
            rows: args.rows,
            depth: args.depth,
            edge: args.edge,
            direction: args.direction,
            to: args.to,
            refresh: args.refresh,
            map_free: args.map_free,
        };
        // Every view resolves the target (a vault scan) and reads files;
        // the graph views additionally walk and parse the vault when
        // cold — blocking work on the blocking pool. The `commits` view
        // reuses the server's HEAD-keyed linked-commits cache.
        let vault = self.vault.clone();
        let target = args.target;
        let view = args.view;
        let cache = Arc::clone(&self.linked_cache);
        let result = tokio::task::spawn_blocking(move || {
            nask_core::unified::read_view_cached(&vault, &target, view, &options, Some(&cache))
                // Read failures ride the ONE envelope shape.
                .map_err(crate::tools::ToolError::rejection)
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("read", &join))??;
        Ok(Json(result))
    }

    /// Unified versioned edit of any target.
    // The tool description carries the op-vocabulary summary only
    // (<=400 chars); the mutation
    // MECHANICS (version comparison, per-op verdict shape, mixed-batch
    // rule, dry-run semantics, per-op validation rules) live in the
    // inputSchema property descriptions (EditArgs/EditOpArg docs) and
    // the nask://reference/op resource.
    #[tool(
        description = "Unified versioned edit of any vault target: one batch of coordinate splices or typed element ops; rejections carry per-op verdicts. dry_run finalises the candidate and reports apply's delta warnings (block mode refuses); delegated ops warn NOT-SIMULATED; search_replace rejects with the op-0 envelope. Details: nask://reference/op.",
        annotations(
            read_only_hint = false,
            idempotent_hint = false,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn edit(
        &self,
        Parameters(args): Parameters<EditArgs>,
    ) -> Result<rmcp::model::CallToolResult, crate::tools::ToolError> {
        // Classify each raw operation by KEY PRESENCE
        // (`op` wins, then `kind`) BEFORE any conversion — the
        // mixed-batch routing rule re-derives membership per raw value,
        // preserving the loud mixed-batch rejection with its per-op
        // verdicts. Membership is ONE class per op: an element op that
        // legitimately carries a `kind` payload field (`callout_add`'s
        // NOTE/TIP/... kind) is an ELEMENT op — `op` presence decides,
        // matching the untagged-deserialize precedence this routing
        // replaces; `kind` only marks a splice when `op` is absent.
        let mut element_count = 0usize;
        let mut splice_count = 0usize;
        for raw in &args.operations {
            match classify_raw_op(raw) {
                Some(RawOpClass::Element) => element_count += 1,
                Some(RawOpClass::Splice) => splice_count += 1,
                None => {}
            }
        }
        if element_count > 0 && splice_count > 0 {
            return Err(crate::tools::ToolError::envelope(edit_rejection_json(
                mixed_batch_rejection(args.operations.len()),
                &self.vault,
                &args.target,
            )));
        }
        // Convert each raw value PER OP so a malformed operation becomes
        // a structured verdict naming its index, its op token, the
        // offending field, and the shape reference — no untagged-enum
        // bisect. Surviving ops pass through unchanged.
        let mut converted: Vec<Option<ConvertedOp>> = Vec::with_capacity(args.operations.len());
        let mut verdicts: Vec<nask_core::edit_batch::OpVerdict> =
            Vec::with_capacity(args.operations.len());
        let mut shape_failed = false;
        for (index, raw) in args.operations.iter().enumerate() {
            match convert_raw_op(index, raw) {
                Ok(op) => {
                    let kind = match &op {
                        ConvertedOp::Element(op) => op.edit_kind(),
                        ConvertedOp::Splice(op) => nask_core::edit_batch::EditKind::from(op.kind),
                        ConvertedOp::SearchReplace(_) => nask_core::edit_batch::EditKind::Update,
                    };
                    verdicts.push(nask_core::edit_batch::OpVerdict::pass(index, kind));
                    converted.push(Some(op));
                }
                Err(verdict) => {
                    shape_failed = true;
                    verdicts.push(verdict);
                    converted.push(None);
                }
            }
        }
        if shape_failed {
            return Err(crate::tools::ToolError::envelope(edit_rejection_json(
                nask_core::unified::UnifiedEditRejection::from(verdicts),
                &self.vault,
                &args.target,
            )));
        }
        // Same-target mutations are ordered by the target's lock before
        // the per-vault lock (target → vault order): take the target
        // lock FIRST, then the per-vault mutation lock, so no task ever
        // holds the vault lock while waiting on a target lock — the
        // same order every other mutating handler uses.
        let _target = self.target_lock(&args.target).await;
        // The edit is a read-modify-write: hold the per-vault mutation
        // lock across the whole cycle so a concurrent tool call cannot
        // write a stale snapshot over this one (snapshot read → batch
        // apply → write).
        let _guard = self.mutation_lock.lock().await;
        // The prose `search_replace` fast-follow must run
        // ALONE in its batch (like the delegated supersedes/category
        // ops) — it re-reads its target through the line seam. A mixed
        // batch is rejected loudly.
        let search_replace_ops: Vec<&SearchReplaceArgs> = converted
            .iter()
            .filter_map(|slot| match slot {
                Some(ConvertedOp::SearchReplace(args)) => Some(args),
                _ => None,
            })
            .collect();
        if !search_replace_ops.is_empty() {
            if converted
                .iter()
                .any(|slot| !matches!(slot, Some(ConvertedOp::SearchReplace(_))))
                || converted.len() > 1
            {
                return Err(crate::tools::ToolError::envelope(edit_rejection_json(
                    nask_core::unified::UnifiedEditRejection::from(
                        (0..converted.len())
                            .map(|index| {
                                nask_core::edit_batch::OpVerdict::fail(
                                    index,
                                    nask_core::edit_batch::EditKind::Update,
                                    "search_replace must run alone in its batch (it re-reads \
                                         the target)"
                                        .to_string(),
                                    "send a single search_replace operation per edit call"
                                        .to_string(),
                                )
                            })
                            .collect::<Vec<_>>(),
                    ),
                    &self.vault,
                    &args.target,
                )));
            }
            let args_ = &search_replace_ops[0];
            // The op-level `anchor_only` opt-out. With it set and no
            // token, the live unique anchor
            // is the only freshness carrier; a SUPPLIED token is still
            // enforced. Without it the mandatory class is unchanged.
            if args_.anchor_only.unwrap_or(false) {
                return match nask_core::unified::search_replace_anchor_only_with_text_policy(
                    &self.vault,
                    &args.target,
                    args.expect_version.as_deref().unwrap_or(""),
                    &args_.anchor,
                    &args_.content,
                    args.dry_run,
                    args.include_text,
                ) {
                    Ok(result) => edit_success(&self.vault, result, None),
                    Err(error) => Err(crate::tools::ToolError::envelope(edit_rejection_json(
                        rejection_of(error),
                        &self.vault,
                        &args.target,
                    ))),
                };
            }
            return match nask_core::unified::search_replace_with_text_policy(
                &self.vault,
                &args.target,
                args.expect_version.as_deref().unwrap_or(""),
                &args_.anchor,
                &args_.content,
                args.dry_run,
                args.include_text,
            ) {
                Ok(result) => edit_success(&self.vault, result, None),
                Err(error) => Err(crate::tools::ToolError::envelope(edit_rejection_json(
                    rejection_of(error),
                    &self.vault,
                    &args.target,
                ))),
            };
        }
        if element_count > 0 {
            let element_ops: Vec<nask_core::element_ops::ElementOp> = converted
                .iter()
                .filter_map(|slot| match slot {
                    Some(ConvertedOp::Element(op)) => Some(op.clone()),
                    _ => None,
                })
                .collect();
            let expect_version = args.expect_version.as_deref().unwrap_or("");
            return match nask_core::unified::edit_elements(
                &self.vault,
                &args.target,
                expect_version,
                &element_ops,
                args.dry_run,
                args.include_text,
            ) {
                Ok(outcome) => {
                    let nask_core::unified::ElementEditOutcome {
                        result,
                        path,
                        verification,
                    } = outcome;
                    edit_success(
                        &self.vault,
                        result,
                        verification.map(|report| (path, report)),
                    )
                }
                // A committed-but-incomplete move is a partial effect: its
                // typed payload rides an `isError` result, never the
                // `applied:false` envelope (which would claim nothing was
                // written).
                Err(error) => match partial_move_of(&error) {
                    Some(partial) => Err(crate::tools::ToolError::Committed(Box::new(
                        crate::tools::partial_move_result(&self.vault, partial),
                    ))),
                    // ONE envelope for every other tool-level edit
                    // failure — the error text is the structured rejection
                    // JSON (applied:false + per-op verdicts + snapshot
                    // version), never an opaque message.
                    None => Err(crate::tools::ToolError::envelope(edit_rejection_json(
                        rejection_of(error),
                        &self.vault,
                        &args.target,
                    ))),
                },
            };
        }
        let operations: Vec<nask_core::unified::UnifiedEditOp> = converted
            .into_iter()
            .filter_map(|slot| match slot {
                Some(ConvertedOp::Splice(op)) => Some(op),
                _ => None,
            })
            .collect();
        let request = nask_core::unified::UnifiedEditRequest {
            target: args.target.clone(),
            version: args.expect_version.clone().unwrap_or_default(),
            operations,
            dry_run: args.dry_run,
            include_text: args.include_text,
        };
        match nask_core::unified::edit(&self.vault, &request) {
            Ok(result) => edit_success(&self.vault, result, None),
            // ONE envelope for every tool-level edit failure — the
            // error text is the structured rejection JSON
            // (applied:false + per-op verdicts + snapshot version),
            // never an opaque single-op message.
            Err(error) => Err(crate::tools::ToolError::envelope(edit_rejection_json(
                rejection_of(error),
                &self.vault,
                &args.target,
            ))),
        }
    }

    /// Make foreign markdown files nask docs, in place.
    ///
    /// A path inside the docs tree takes the frontmatter route (the auto
    /// fields are added and the body is preserved). A path outside both
    /// content roots takes the register route: the file becomes a managed
    /// document where it is, and no byte of it is written. Each result
    /// reports the route it took; a register entry that shares its stem
    /// lists every candidate and the spelling that names each one.
    /// Re-importing a registered path with another `doc_type` updates the
    /// entry's declared type and leaves the file untouched.
    ///
    /// An ADR keeps the number it names, in its file name or in its `adr`
    /// field, and takes the next free number when it names none; the
    /// number is written in the frontmatter and welded into the
    /// destination name. A number another document claims, or two
    /// disagreeing claims in one source, refuse the import before anything
    /// is written.
    #[tool(
        description = "Make foreign markdown nask docs: a docs-tree path takes the frontmatter route (auto fields added, body preserved); an out-of-root path is registered in place, left byte-identical, and declared as the requested doc_type (default raw; a re-import with another type updates the entry). An ADR keeps the number it names and takes the next free one when it names none; a claimed number refuses. skeleton_only backfills headings, raw imports shape-free. Details: nask://guide/docs.",
        annotations(
            read_only_hint = false,
            idempotent_hint = true,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn doc_import(
        &self,
        Parameters(args): Parameters<DocImportArgs>,
    ) -> Result<Json<DocImportResult>, crate::tools::ToolError> {
        // Import writes files: hold the per-vault mutation lock so
        // concurrent tool calls cannot interleave read-modify-write
        // cycles on the same tree.
        let _guard = self.mutation_lock.lock().await;
        let opts = nask_core::doc::ImportOptions {
            dry_run: args.dry_run,
            skeleton_only: args.skeleton_only,
            raw: args.raw,
        };
        let annotations = crate::tool_annotations_from_router(&self.tool_router);
        // Thread the caller version into the checked seam: an empty or
        // omitted token is allowed on a fully fresh batch (no overwrite
        // path); a stale token on any per-file overwrite path is
        // rejected loudly.
        let token = args.expect_version.as_deref().unwrap_or("");
        let mut files = Vec::with_capacity(args.paths.len());
        for input in &args.paths {
            let target = match doc::resolve_import(&self.vault, input) {
                Ok(target) => target,
                Err(error) => {
                    files.push(import_error(input, &error.to_string()));
                    continue;
                }
            };
            if target.route == doc::ImportRoute::Register {
                match doc::import_register_entry(
                    &self.vault,
                    &target.path,
                    opts,
                    args.doc_type.as_deref(),
                    &annotations,
                ) {
                    Ok(doc::RegisterImportOutcome::Registered {
                        key: _,
                        declared_type,
                        collision,
                        collision_error,
                    }) => {
                        files.push(DocImportFileResult {
                            path: nask_core::graph::vault_relative_path(&self.vault, &target.path),
                            relocated_from: None,
                            expected_base: None,
                            outcome: "registered".to_string(),
                            route: "register".to_string(),
                            doc_type: declared_type,
                            added: Vec::new(),
                            sections_added: Vec::new(),
                            error: None,
                            collision: collision.map(stem_collision),
                            collision_error,
                            warnings: Vec::new(),
                            warnings_count: 0,
                            warnings_truncated: false,
                        });
                    }
                    Ok(doc::RegisterImportOutcome::Updated {
                        key: _,
                        declared_type,
                        previous_type: _,
                    }) => {
                        files.push(DocImportFileResult {
                            path: nask_core::graph::vault_relative_path(&self.vault, &target.path),
                            outcome: "updated".to_string(),
                            route: "register".to_string(),
                            doc_type: declared_type,
                            ..DocImportFileResult::empty()
                        });
                    }
                    Ok(doc::RegisterImportOutcome::AlreadyManaged) => {
                        files.push(DocImportFileResult {
                            path: nask_core::graph::vault_relative_path(&self.vault, &target.path),
                            outcome: "already_managed".to_string(),
                            route: "register".to_string(),
                            ..DocImportFileResult::empty()
                        });
                    }
                    Err(error) => files.push(import_error(
                        &nask_core::graph::vault_relative_path(&self.vault, &target.path),
                        &error.to_string(),
                    )),
                }
                continue;
            }
            let path = target.path;
            match doc::import_frontmatter_entry(
                &self.vault,
                &path,
                opts,
                args.doc_type.as_deref(),
                token,
            ) {
                Ok(doc::ImportOutcome::Converted {
                    added,
                    sections_added,
                    doc_type,
                    path,
                    relocated_from,
                }) => {
                    // The converted file's artifact findings ride this
                    // file's payload as bounded structured warnings, read at
                    // the path the file landed at.
                    let mut result = DocImportFileResult {
                        path: nask_core::graph::vault_relative_path(&self.vault, &path),
                        relocated_from: relocated_from
                            .map(|from| nask_core::graph::vault_relative_path(&self.vault, &from)),
                        expected_base: None,
                        outcome: "converted".to_string(),
                        route: "frontmatter".to_string(),
                        doc_type,
                        added,
                        sections_added,
                        error: None,
                        collision: None,
                        collision_error: None,
                        warnings: Vec::new(),
                        warnings_count: 0,
                        warnings_truncated: false,
                    };
                    result.set_warnings(crate::tools::file_warnings(&self.vault, &path));
                    files.push(result);
                }
                Ok(doc::ImportOutcome::AlreadyNote {
                    expected_base,
                    path,
                    relocated_from,
                    added,
                }) => files.push(DocImportFileResult {
                    path: nask_core::graph::vault_relative_path(&self.vault, &path),
                    relocated_from: relocated_from
                        .map(|from| nask_core::graph::vault_relative_path(&self.vault, &from)),
                    expected_base: expected_base
                        .map(|base| nask_core::graph::vault_relative_path(&self.vault, &base)),
                    outcome: "already_doc".to_string(),
                    route: "frontmatter".to_string(),
                    added,
                    ..DocImportFileResult::empty()
                }),
                Ok(doc::ImportOutcome::AlreadyManaged) => files.push(DocImportFileResult {
                    path: nask_core::graph::vault_relative_path(&self.vault, &path),
                    outcome: "already_managed".to_string(),
                    route: "register".to_string(),
                    ..DocImportFileResult::empty()
                }),
                Err(error) => files.push(import_error(
                    &nask_core::graph::vault_relative_path(&self.vault, &path),
                    &error.to_string(),
                )),
            }
        }
        Ok(Json(DocImportResult { files }))
    }

    /// Rename a doc to a new destination (`new_stem` or `path`, exactly one)
    /// and update the inbound `wikilink/markdown_link` references the move
    /// can relocate.
    #[tool(
        description = "Rename a doc's file stem (new_stem) or move it to an explicit vault-root-relative .md destination (path) and update the inbound references the move can relocate; exactly one of the two is required. A registered file's destination is its new register key, and a rename may not cross the content-root boundary between the register and the docs tree. An id-spelled reference stays byte-identical, and a reference inside a managed ## History or ## Comments span is never rewritten (the report names the file when the move would have invalidated it). A markdown destination that resolves to nothing before the move but would resolve to a file after it is refused before any write. Version-checked, safe-slug-validated, changed: false on a no-op. Details: nask://guide/editing.",
        annotations(
            read_only_hint = false,
            idempotent_hint = true,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn doc_rename(
        &self,
        Parameters(args): Parameters<params::DocRenameParams>,
    ) -> Result<rmcp::model::CallToolResult, crate::tools::ToolError> {
        // Per-target serialization: same-target mutations are ordered
        // by the target's lock before the per-vault lock.
        let _target = self.target_lock(&args.id).await;
        // Rename + inbound rewrites: hold the per-vault mutation lock
        // across the whole cycle so a concurrent tool call cannot
        // interleave inbound-link rewrites.
        let _guard = self.mutation_lock.lock().await;
        let doc = doc::read_doc(&self.vault, &args.id)
            // ONE envelope on the issue/doc mutation family.
            .map_err(crate::tools::ToolError::rejection)?;
        let doc_id = doc.field_str("id").unwrap_or_default();
        let old_path = doc.path;
        let pre_text = doc.doc.to_markdown();
        let annotations = crate::tool_annotations_from_router(&self.tool_router);
        // The rewritten set comes from the transaction itself: a second
        // graph snapshot would be a different view of the vault from the
        // one that did the writes.
        let outcome = match doc::doc_rename_checked_reporting_with_destination_annotated(
            &self.vault,
            &args.id,
            args.new_stem.as_deref(),
            args.path.as_deref(),
            args.expect_version.as_deref().unwrap_or(""),
            &annotations,
        ) {
            Ok(outcome) => outcome,
            // A move that wrote before it failed is a partial effect: the
            // result carries where the document is, which phases completed,
            // and the retry token — never an `applied:false` envelope.
            Err(doc::DocError::PartialMove(partial)) => {
                return Ok(crate::tools::partial_move_result(&self.vault, &partial));
            }
            Err(error) => return Err(crate::tools::ToolError::rejection(error)),
        };
        let new_path = outcome.path;
        let new_version = outcome.version;
        let warnings = nask_core::warning::BoundedWarnings::new(outcome.warnings);
        // The result reports one spelling for both sides: the document's
        // address, not its resolved write path. The two differ under a
        // symlinked docs root, and comparing across them reports a change
        // for a no-op and two addresses for one file.
        let from_path = doc::walked_spelling(&self.vault, &old_path);
        // The report is total: an enrichment that cannot finish degrades
        // through `verification_incomplete`, so a move that committed can
        // never come back as an unapplied envelope here.
        let verification = nask_core::graph::rename_report(
            &self.vault,
            &old_path,
            &new_path,
            nask_core::graph::RenameCoverage {
                rewritten: &outcome.rewritten,
                skipped: &outcome.skipped,
                managed_write: outcome.managed_write,
                register: Some(&outcome.register),
                stale_forward_targets: &outcome.stale_forward_targets,
            },
            &pre_text,
        );
        let result = DocRenameResult {
            id: doc_id,
            from: nask_core::graph::vault_relative_path(&self.vault, &from_path),
            to: nask_core::graph::vault_relative_path(&self.vault, &new_path),
            changed: from_path != new_path,
            version: new_version,
            verification,
            warnings: warnings.warnings,
            warnings_count: warnings.count,
            warnings_truncated: warnings.truncated,
        };
        // The payload is plain data (strings, bools, counts), so a
        // serialization failure is infrastructure, not a domain outcome.
        let payload = serde_json::to_value(&result).map_err(|error| {
            crate::tools::ToolError::Protocol(rmcp::ErrorData::internal_error(
                format!("doc_rename result could not be serialized: {error}"),
                None,
            ))
        })?;
        // The CLI's fail condition, on the same terms: a failed link check
        // after the plan proved itself is a contract violation. The rename
        // COMMITTED, so the result carries the verification — an envelope
        // claiming the mutation was not applied would be false, and the
        // unresolved files it names are what the caller acts on.
        Ok(
            match nask_core::graph::rename_verification_notice(
                &self.vault,
                &new_path,
                &result.verification,
            ) {
                Some(notice) => crate::tools::committed_with_findings(&notice, payload),
                None => rmcp::model::CallToolResult::structured(payload),
            },
        )
    }
}

/// Arguments for `doc_create` (mirrors `nask doc create`).
//
// Stays dual-defined: the CLI takes the body via
// `--body-file` (`-`/stdin transport rule — complex content never
// travels through argv) and repeatable `--field KEY=VALUE` pairs parsed
// with YAML scalar semantics; the wire carries `body` and a JSON-value
// `fields` map. Unifying on either shape drifts the wire contract or
// changes the CLI UX.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocCreateArgs {
    /// Doc type — a built-in type or one registered/shaped via doc_types: in this vault's nask.yaml. The effective type manifest (built-ins with the vault's overrides applied) is served at nask://schema; nask://reference/doc-types is the static catalog.
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub doc_type: String,
    /// Doc title (also used for the slugged file name).
    pub title: String,
    /// Optional body override; rendered instead of the type's template.
    #[serde(default)]
    pub body: Option<String>,
    /// Research category for research-note docs: the docs/research/<category>/ subdir (default projects).
    #[serde(default)]
    #[expect(
        rustdoc::invalid_html_tags,
        reason = "model-facing schema text is plain prose; angle-bracket examples are literal text"
    )]
    pub category: Option<String>,
    /// Optional destination: a value ending in .md names the file, a value ending in / names the directory (the file name derives from the title). Inside the docs tree the document is a nask doc with frontmatter; outside both content roots it is registered in nask.yaml and written without frontmatter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Extra frontmatter fields keyed by name (the CLI's repeatable --field KEY=VALUE); values use JSON scalar semantics (a number is an int, a string stays a string). Reserved keys (id, type, title, created, updated) are rejected loudly; values win over template defaults; undeclared keys pass through.
    #[serde(default)]
    pub fields: Option<std::collections::BTreeMap<String, serde_json::Value>>,
}

/// Arguments for `read` (mirrors the top-level `nask read` command — the
/// unified read surface over any target, switched by view).
//
// The `view` enum values are LOAD-BEARING on the wire: they are the
// fold-route discriminators the surface-eval harness extracts (the
// scope/element convention, generalized) — do not rename them.
//
// Stays dual-defined: field descriptions differ per
// frontend (the CLI documents `--range LO HI` / `protected` flag UX,
// the wire documents `[lo, hi]` / `protected: true`), so a shared doc
// comment would change one of the two gated surfaces.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    /// Target reference: doc id/file stem/documented path, issue id, archived issue id, or a plain Markdown path under the vault.
    pub target: String,
    /// Which view to render: full (the default — the numbered read of any target, leading with the canonical section map), map (the section map only — bounded structure, no body), slice (the map plus one targeted slice by section or range), markdown (the cooked read: the canonical document text for every target kind, with no map and no caps), version (the bare version-token fetch, constant cost, no body), meta (doc and live-issue metadata), section/table (doc, live-issue, archived, and plain-Markdown targets), toc (doc targets only — a non-doc target has no auto-TOC subject), links (the link neighborhood of one graph node — imported doc including register entries, live issue, archived issue), integrity (the link-integrity report of a file target), neighbors (the typed N-hop neighborhood of any resolvable target), path (the shortest typed path to the to endpoint), overview (the deterministic whole-vault summary — the target param is ignored), or commits (the git commits linked to an issue by commit-message references — target is an issue id). Each view value's description lists the parameters it accepts; a parameter that does not apply to the chosen view is rejected loudly.
    #[serde(default)]
    pub view: nask_core::unified::ReadView,
    /// 1-based inclusive line range in full-document coordinates ([lo, hi], e.g. [1, 100]); disables the 2,048-line cap only; the 2,000-character per-line cap remains. full and slice only.
    #[serde(default)]
    pub range: Option<(usize, usize)>,
    /// Include hidden protected lines (managed History/Comments sections and managed frontmatter fields), each flagged protected: true. full and slice only.
    #[serde(default)]
    pub all: bool,
    /// Root-anchored heading path of the target section (each segment a heading title, matched exactly against a section-map entry — unknown or ambiguous paths error loudly with line context). section, table, and slice only.
    #[serde(default)]
    pub section: Vec<String>,
    /// 1-based inclusive data-row range ([lo, hi]) slicing the section's table rows below the header; omitted returns every row. table only.
    #[serde(default)]
    pub rows: Option<(usize, usize)>,
    /// The hop depth (1..=3); neighbors only. Defaults to 1.
    #[serde(default)]
    pub depth: Option<usize>,
    /// The edge filter name (all | wikilink | related | supersedes | blocked_by | blocks); neighbors and path only. Defaults to all.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub edge: Option<String>,
    /// The direction name (both | in | out); neighbors only. Defaults to both.
    #[serde(default)]
    pub direction: Option<String>,
    /// The other endpoint reference; path only.
    #[serde(default)]
    pub to: Option<String>,
    /// Bypass the file_unchanged stub: serve the body even when this session already received the same version and span (the recovery path after session churn or compaction). full and slice only.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub refresh: bool,
    /// Omit the canonical section map from the payload (the map-free mode): full and slice serve map: [] instead of the section inventory — a smaller per-call payload when the caller only needs the lines. The map view serves the map by definition and rejects the flag.
    #[serde(default)]
    pub map_free: bool,
}

/// Arguments for `edit` (mirrors the top-level `nask edit` command — the
/// unified versioned edit surface over any target).
///
/// The doc comments here are LOAD-BEARING wire descriptions: the tool
/// description carries only the op-vocabulary summary, and the mutation
/// MECHANICS live in these inputSchema property descriptions (full
/// per-op validation rules are served at the `nask://reference/op`
/// resource).
//
// Stays dual-defined: the CLI binds operations via
// single-op flags or a `batch` JSON payload read from stdin/`@file`
// (the argv transport rule), while the wire carries the typed
// `operations` array directly — different input transports by design.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    /// Target reference: doc id/stem/path under docs/, an issue id, or a plain Markdown path under the vault. The resolved entity is the batch's target. On issues: live issues accept the link and wikilink ops, the body-content ops (sections, tables, items, callouts, code blocks, details), the relationships ops (related, supersedes, deps), and the line ops; archived issues keep the relationships and line ops. Comment content is written through the comments tool alone (op: add appends, op: update replaces a body). The dependency pair (deps_add/deps_remove) is issue-to-issue and rejects doc targets. Frontmatter and category stay doc-only; ## Related stays with related_add, ## Subtasks with issue_update's subtask op, and the History/Comments tail stays protected.
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub target: String,
    /// Expect-version token for the target's current bytes: the write boundary compares it against the current content, and a stale token rejects the whole batch with per-op verdicts carrying expected and current tokens. Any surface that serves the token works; read before editing is guidance, not a gate. Optional on the append/insert operations (without a token the write proceeds safely on its own; a supplied token is still enforced) and required on the guarded operations — an absent token where the operation requires one is the typed precondition_required outcome, never a transport error.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub expect_version: Option<String>,
    /// The operations, in caller order. One vocabulary per batch — a batch cannot mix coordinate splices and typed element ops. Typed element ops ({"op": "<name>", ...}) run on the target entity through one constructor; per-op validation rules and defaults are served at the nask://reference/op resource. Solo ops: category_set, supersedes_add, supersedes_remove, deps_add, deps_remove, line_insert, line_replace, line_remove, and search_replace must be the sole op of their batch (each writes outside the ordinary text chain). Under dry_run the simulated batch finalises the candidate and reports the same artifact delta warnings as apply (block mode refuses a newly introduced finding); the delegated ops (category_set, the supersedes and deps pairs, and the line trio) are not simulated — each emits one structured NOT-SIMULATED warning, its elements report keeps changed: false with no details note, and no ops verdict is synthesised; search_replace rejects dry_run loudly with the op-0 rejection envelope carrying the target's current version. Every operation is classified BEFORE anything is written: a rejected batch (stale token, malformed op, rejected input, protected managed content, payload limit) writes ZERO bytes and returns an error whose message is the JSON rejection envelope {applied: false, error, ops: [{op, kind, ok, reason?, suggestion?}], version?} — one verdict per input operation in input order, each failure with its reason and a recovery suggestion, plus the target's pre-edit snapshot version whenever a snapshot exists. Each element is converted per op: a malformed operation is named by its batch index, its op token, the offending field, and the expected shape — e.g. frontmatter_set: unknown field bogus, expected one of field, value, string (shape reference: nask://reference/op) — never an opaque untagged-enum message, so a dense batch never needs an op-by-op bisect.
    #[schemars(schema_with = "edit_ops_arg_schema")]
    #[serde(deserialize_with = "deserialize_operations")]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    #[expect(
        rustdoc::invalid_html_tags,
        reason = "model-facing schema text is plain prose; angle-bracket examples are literal text"
    )]
    pub operations: Vec<serde_json::Value>,
    /// Validate and report without writing anything. A changed batch returns the post-prepare candidate text and the same artifact delta warnings as apply (under conformance.writes: block a newly introduced finding refuses the simulation as it refuses the write), under the pre-edit snapshot token. The delegated ops (category_set, the supersedes and deps pairs, the line trio) are not simulated — each emits one structured NOT-SIMULATED warning, its elements report keeps changed: false with no details note, and no ops verdict is synthesised; search_replace rejects dry_run loudly with the op-0 rejection envelope carrying the target's current version.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub dry_run: bool,
    /// Response text policy: the resulting document is OMITTED from a successful result by default (text_omitted: true reports the omission) — the version token and per-op verdicts suffice, and a re-read on demand is one read call (a compacted caller can recover the text with read {refresh: true}). include_text: true echoes the full resulting document in the result's text field.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub include_text: bool,
}

/// The wire schema of the raw `operations` array: the field carries
/// raw JSON values at the
/// args boundary (so a malformed op reaches the handler for per-op
/// diagnosis), but the SCHEMA is exactly the generated `Vec<EditOpArg>`
/// array schema — `{"type":"array","items":{"$ref":"#/$defs/EditOpArg"}}`.
fn edit_ops_arg_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    <Vec<EditOpArg> as schemars::JsonSchema>::json_schema(generator)
}

/// Deserialize the raw `operations` array:
/// a proper JSON array passes through unchanged; a JSON-ENCODED STRING of
/// an array (a flattened shape agent clients may emit) is decoded and
/// accepted; every other shape keeps
/// serde's sequence-oriented error, and a string that is not valid JSON,
/// or that decodes to a non-array, fails loudly naming the decode
/// failure.
fn deserialize_operations<'de, D>(deserializer: D) -> Result<Vec<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match value {
        serde_json::Value::Array(operations) => Ok(operations),
        serde_json::Value::String(encoded) => {
            let decoded = serde_json::from_str::<serde_json::Value>(&encoded).map_err(|error| {
                serde::de::Error::custom(format!(
                    "operations is a JSON-encoded string that does not decode: {error}; \
                     send a JSON array of operations"
                ))
            })?;
            serde_json::from_value::<Vec<serde_json::Value>>(decoded).map_err(|error| {
                serde::de::Error::custom(format!(
                    "operations is a JSON-encoded string that decodes to a non-array value: \
                     {error}; send a JSON array of operations"
                ))
            })
        }
        other => serde_json::from_value::<Vec<serde_json::Value>>(other)
            .map_err(serde::de::Error::custom),
    }
}

/// The retired comment-write op tag a raw operation carries, if any: the
/// comment pair left the `edit` wire — the `comments` tool is the one
/// door for comment writes.
fn retired_comment_op(raw: &serde_json::Value) -> Option<&'static str> {
    match raw.get("op").and_then(serde_json::Value::as_str) {
        Some("comment_add") => Some("comment_add"),
        Some("comment_update") => Some("comment_update"),
        _ => None,
    }
}

/// The successor suggestion for a retired comment-write op: the ONE
/// `comments` tool op that owns the capability (no interior whitespace
/// runs — the wire strings carry none).
fn retired_comment_suggestion(tag: &str) -> String {
    if tag == "comment_add" {
        "comments {op: add, body, reply_to?} appends a comment — the comments tool is \
         the one door for comment writes"
            .to_string()
    } else {
        "comments {op: update, comment_id, body, expect_version} replaces a comment body \
         (fetch it first with op: show) — the comments tool is the one door for comment \
         writes"
            .to_string()
    }
}

/// One converted `operations` element: a typed element op or
/// a coordinate splice already lowered to the core unified operation.
enum ConvertedOp {
    /// A typed element op (`{"op": "<name>", ...}`).
    Element(nask_core::element_ops::ElementOp),
    /// A coordinate splice lowered to the unified operation.
    Splice(nask_core::unified::UnifiedEditOp),
    /// The prose `search_replace` fast-follow.
    SearchReplace(SearchReplaceArgs),
}

/// The membership class of one RAW operation, derived by key presence
/// (`op` = element, `kind` = splice) BEFORE conversion — the Design A
/// mixed-batch routing rule.
enum RawOpClass {
    /// Typed element op (`{"op": ...}`).
    Element,
    /// Coordinate splice (`{"kind": ...}`).
    Splice,
}

fn classify_raw_op(raw: &serde_json::Value) -> Option<RawOpClass> {
    if raw.get("op").is_some() {
        Some(RawOpClass::Element)
    } else if raw.get("kind").is_some() {
        Some(RawOpClass::Splice)
    } else {
        None
    }
}

/// The per-op shape-failure verdict: names the op token
/// from the wire, serde's field-level diagnostic, and the shape
/// reference — the diagnostic the 11-op bisect session needed.
fn op_shape_verdict(
    index: usize,
    raw: &serde_json::Value,
    error: &serde_json::Error,
) -> nask_core::edit_batch::OpVerdict {
    let name = raw
        .get("op")
        .and_then(serde_json::Value::as_str)
        .or_else(|| raw.get("kind").and_then(serde_json::Value::as_str))
        .unwrap_or("unrecognized shape");
    nask_core::edit_batch::OpVerdict::fail(
        index,
        nask_core::edit_batch::EditKind::Update,
        format!("{name}: {error} (shape reference: nask://reference/op)"),
        "match the op's documented fields at nask://reference/op — check field names and types"
            .to_string(),
    )
}

/// Convert ONE raw operation with per-op diagnostics.
/// A shape failure becomes a structured verdict; the batch never fails
/// with an opaque untagged-enum message.
fn convert_raw_op(
    index: usize,
    raw: &serde_json::Value,
) -> Result<ConvertedOp, nask_core::edit_batch::OpVerdict> {
    match classify_raw_op(raw) {
        Some(RawOpClass::Element) => {
            // The prose search_replace fast-follow is
            // discriminated by its `op` name and routed to its own seam.
            if raw.get("op").and_then(serde_json::Value::as_str) == Some("search_replace") {
                return serde_json::from_value::<SearchReplaceArgs>(raw.clone())
                    .map(ConvertedOp::SearchReplace)
                    .map_err(|error| op_shape_verdict(index, raw, &error));
            }
            // The retired comment pair: comment content is written
            // through the `comments` tool alone; the edit wire carries no
            // comment op. The rejection names the op and its successor in
            // the house shape (boundary, then the one correct door).
            if let Some(retired) = retired_comment_op(raw) {
                return Err(nask_core::edit_batch::OpVerdict::fail(
                    index,
                    nask_core::edit_batch::EditKind::Update,
                    format!(
                        "{retired} retired from the edit tool — comment content is written \
                         through the comments tool alone"
                    ),
                    retired_comment_suggestion(retired),
                ));
            }
            serde_json::from_value::<nask_core::element_ops::ElementOp>(raw.clone())
                .map(ConvertedOp::Element)
                .map_err(|error| op_shape_verdict(index, raw, &error))
        }
        Some(RawOpClass::Splice) => serde_json::from_value::<SpliceArgs>(raw.clone())
            .map_err(|error| op_shape_verdict(index, raw, &error))
            .and_then(|splice| {
                splice
                    .to_unified_op()
                    .map(ConvertedOp::Splice)
                    .map_err(|message| {
                        nask_core::edit_batch::OpVerdict::fail(
                        index,
                        nask_core::edit_batch::EditKind::Update,
                        message,
                        "fix the operation's kind/selector fields — the shapes are documented at \
                         nask://reference/op"
                            .to_string(),
                    )
                    })
            }),
        None => Err(nask_core::edit_batch::OpVerdict::fail(
            index,
            nask_core::edit_batch::EditKind::Update,
            "an operation needs an op key (typed element op) or a kind key (coordinate \
             splice)"
                .to_string(),
            "see both vocabularies at nask://reference/op; send ONE vocabulary per batch"
                .to_string(),
        )),
    }
}

/// The committed-but-incomplete move carried by a unified-edit error, when
/// the error is one.
fn partial_move_of(
    error: &nask_core::unified::UnifiedEditError,
) -> Option<&nask_core::doc::PartialMove> {
    match error {
        nask_core::unified::UnifiedEditError::Docs(nask_core::doc::DocError::PartialMove(
            partial,
        )) => Some(partial),
        _ => None,
    }
}

/// Map a core edit error onto the ONE rejection envelope (single
/// source): a core `Rejected` rides its own verdicts; every other
/// tool-level failure wraps into the same shape. A failure carrying the
/// typed mutation precondition contributes the CURRENT token as the
/// envelope version (the agent needs it to re-read and retry).
fn rejection_of(
    error: nask_core::unified::UnifiedEditError,
) -> nask_core::unified::UnifiedEditRejection {
    let version = precondition_current(&error);
    match error {
        nask_core::unified::UnifiedEditError::Rejected(rejection) => rejection,
        other => nask_core::unified::UnifiedEditRejection {
            version,
            applied: false,
            error: other.to_string(),
            ops: Vec::new(),
            class: nask_core::telemetry::precondition_of(&other)
                .map(|precondition| precondition.class().to_string()),
        },
    }
}

/// The current token a typed precondition outcome carries, wherever the
/// unified error folded it (the seam outcome; the envelope needs it to
/// re-read and retry).
fn precondition_current(error: &nask_core::unified::UnifiedEditError) -> Option<String> {
    use nask_core::unified::UnifiedEditError;
    let (UnifiedEditError::Precondition(precondition)
    | UnifiedEditError::Batch(nask_core::edit_batch::EditBatchError::Precondition(
        precondition,
    ))
    | UnifiedEditError::Docs(nask_core::doc::DocError::Precondition(precondition))
    | UnifiedEditError::Issues(nask_core::issue::IssueError::Precondition(precondition))
    | UnifiedEditError::Links(nask_core::links::LinksError::Precondition(precondition))) = error
    else {
        return None;
    };
    precondition.current().map(str::to_string)
}

/// Serialize a rejection envelope, stamping the target's pre-edit
/// snapshot version when the rejection does not already carry one and a
/// snapshot exists (the failure path carries the version the agent
/// needs to re-read).
fn edit_rejection_json(
    mut rejection: nask_core::unified::UnifiedEditRejection,
    vault: &Vault,
    target: &str,
) -> String {
    if rejection.version.is_none() {
        rejection.version = snapshot_version(vault, target);
    }
    serde_json::to_string(&rejection).unwrap_or_else(|_| rejection.error.clone())
}

/// Best-effort pre-edit snapshot version of a target reference
/// (`None` when the target itself cannot be resolved or read — the
/// envelope's `version` is present only when a snapshot exists).
fn snapshot_version(vault: &Vault, target: &str) -> Option<String> {
    nask_core::target::resolve(vault, target)
        .ok()
        .and_then(|resolved| nask_core::edit_batch::Snapshot::read(vault, &resolved).ok())
        .map(|snapshot| snapshot.version().to_string())
}

/// One coordinate-splice operation of the unified edit tool (the legacy flat form: kind/range/section/text).
//
// Rides [`EditArgs`] — see the dual-definition note there.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpliceArgs {
    /// Operation kind: insert | update | replace | delete (default update). update preserves the selected range's line termination (following lines keep their numbers); replace writes the payload exactly as supplied, so a payload that drops or adds the range's trailing newline changes the following line structure (the result carries an advisory naming the class and the real shift). A payload that would merge a following heading into its last line (a section or byte range whose trailing separator is not re-supplied) is refused as a structural error naming the separator contract.
    #[serde(default = "default_edit_kind")]
    pub kind: String,
    /// 1-based inclusive line range for the operation ([lo, hi]); for insert, one cursor line (line_count + 1 addresses EOF). Mutually exclusive with section.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub range: Option<(usize, usize)>,
    /// Root-anchored section path selector for the operation (heading titles, matched exactly, first match wins), e.g. ["Example", "Summary"]. Mutually exclusive with range.
    #[serde(default)]
    #[expect(
        clippy::doc_link_with_quotes,
        reason = "model-facing schema text is plain prose; the quoted example is not a doc link"
    )]
    pub section: Option<Vec<String>>,
    /// Replacement or insertion payload; delete operations ignore it.
    #[serde(default)]
    pub text: String,
}

fn default_edit_kind() -> String {
    "update".to_string()
}

impl SpliceArgs {
    /// Convert to the core unified operation.
    fn to_unified_op(&self) -> Result<nask_core::unified::UnifiedEditOp, String> {
        let kind = match self.kind.as_str() {
            "insert" => nask_core::unified::UnifiedEditKind::Insert,
            "update" => nask_core::unified::UnifiedEditKind::Update,
            "replace" => nask_core::unified::UnifiedEditKind::Replace,
            "delete" => nask_core::unified::UnifiedEditKind::Delete,
            other => {
                return Err(format!(
                    "unknown edit kind {other:?}; expected insert, update, replace, or delete"
                ));
            }
        };
        if self.range.is_some() && self.section.is_some() {
            return Err(
                "an edit operation cannot carry both a line range and a section path".to_string(),
            );
        }
        Ok(nask_core::unified::UnifiedEditOp {
            kind,
            text: self.text.clone(),
            range: self.range,
            section: self.section.clone(),
        })
    }
}

/// One operation of the unified edit tool: EITHER a typed element operation tagged with its "op" discriminator OR a coordinate splice over snapshot lines/sections. Splice objects accept only the keys kind, range, section, and text; a present op key wins and routes the object by its op name — an element op, or the search_replace op — and callout_add requires its kind payload field.
//
// Discriminator convention: `ElementOp` is serde-internally tagged, so
// schemars emits its `oneOf` members each carrying an
// `properties.op.const` — the machine-readable surface the
// surface-eval harness extracts.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
#[expect(
    clippy::doc_markdown,
    reason = "model-facing schema text is plain prose with no markdown backticks"
)]
#[expect(
    rustdoc::invalid_html_tags,
    reason = "model-facing schema text is plain prose; angle-bracket examples are literal text"
)]
pub enum EditOpArg {
    /// A typed element operation ({"op": "<name>", ...}).
    Element(nask_core::element_ops::ElementOp),
    /// A coordinate splice ({"kind", "range"|"section", "text"}).
    Splice(SpliceArgs),
    /// The prose-level search_replace fast-follow: {"op": "search_replace", "anchor", "content"} — replace a UNIQUE anchor (exact-first, then the whitespace/similarity tolerant tier) with content, atomically, through the versioned snapshot. Must run ALONE in its batch.
    SearchReplace(SearchReplaceArgs),
}

/// Payload of the search_replace op: the prose fast-follow edit. anchor is the unique string to find (a non-unique or missing anchor is a loud per-op rejection with closest-line suggestions); content replaces the unique matched line, preserving every protected-range guard and returning the full verification report. anchor_only with no expect_version makes the live unique anchor the only freshness carrier — the call knowingly gives up whole-file freshness (a semantic-dependency risk, never a data-loss risk: only the matched region is replaced). A SUPPLIED expect_version is still enforced, and an ambiguous or missing anchor still rejects loudly. Only the token-bound default applies without it. dry_run: true rejects loudly with the op-0 rejection envelope carrying the target's current version.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::doc_markdown,
    reason = "model-facing schema text is plain prose with no markdown backticks"
)]
pub struct SearchReplaceArgs {
    /// The discriminator — always search_replace.
    #[serde(rename = "op")]
    pub op: String,
    /// The unique anchor string to find and replace.
    pub anchor: String,
    /// The replacement text.
    pub content: String,
    /// Anchor-only: run under the live unique anchor as the only freshness carrier when no expect_version is supplied. Omitted/false keeps the token-bound default.
    #[serde(default)]
    pub anchor_only: Option<bool>,
}

/// The structured rejection for a batch that MIXES coordinate splices
/// and typed element ops (element ops run on the document level while
/// splices address frozen snapshot coordinates; a single batch cannot
/// order them against each other safely).
#[must_use]
fn mixed_batch_rejection(count: usize) -> nask_core::unified::UnifiedEditRejection {
    let reason = "a batch cannot mix coordinate-range operations and typed element ops".to_string();
    let suggestion =
        "split into two edit calls: one with line/section splices, one with op-tagged element ops"
            .to_string();
    let verdicts: Vec<nask_core::edit_batch::OpVerdict> = (0..count)
        .map(|index| {
            nask_core::edit_batch::OpVerdict::fail(
                index,
                nask_core::edit_batch::EditKind::Update,
                reason.clone(),
                suggestion.clone(),
            )
        })
        .collect();
    nask_core::unified::UnifiedEditRejection::from(verdicts)
}

/// Arguments for `doc_import` (mirrors `nask doc import`).
//
// Stays dual-defined: the CLI takes `PathBuf`
// positionals with positionally-matched `--version` tokens; the wire
// takes string paths plus a single optional version — the shapes
// diverge by design.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocImportArgs {
    /// Files to make nask docs: a docs-tree path, or a vault-root-relative path outside it (which is registered in place).
    pub paths: Vec<String>,
    /// Print what would change without writing (nothing is written).
    #[serde(default)]
    pub dry_run: bool,
    /// Backfill the doc type's missing required sections as bare headings — skeleton-only, never template placeholder prose (off by default — the body is preserved byte-for-byte).
    #[serde(default)]
    pub skeleton_only: bool,
    /// Import as the shape-free raw caliber: no required sections, title optional, no backfill (a declared type of another name is preserved verbatim as original_type).
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub raw: bool,
    /// Declare the document's type (defaults to raw for an in-place file; a re-import of a registered path with a different type updates the entry's declared type).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_type: Option<String>,
    /// Caller-supplied expect-version token for the doc's current bytes — required for the overwrite path (re-import that rewrites an existing nask doc's frontmatter). The fresh-conversion path (foreign file → nask doc) needs no token because the freshly generated artifact IS the version. An empty or omitted token is allowed when no per-file input takes the overwrite path.
    #[serde(default)]
    pub expect_version: Option<String>,
}

/// Summarize a doc from the register snapshot the listing loaded. The
/// warning companions start empty; callers that write a file populate them
/// from the produced artifact ([`crate::tools::file_warnings`]). The id,
/// type and status are the register's answers for the document, and the
/// title is the display title (frontmatter → first H1 → stem), so the
/// `list` tool's doc arm renders neither an empty title for a title-less
/// doc nor an id, type or status the register denies.
pub(crate) fn summarize_doc(
    vault: &Vault,
    register: &doc::DocRegister,
    doc: &doc::Doc,
) -> DocSummary {
    DocSummary {
        id: register.reported_id(doc).unwrap_or_default(),
        path: nask_core::graph::vault_relative_path(vault, &doc.path),
        doc_type: register.reported_type(doc),
        title: doc::display_title(doc),
        status: register.reported_status(doc),
        warnings: Vec::new(),
        warnings_count: 0,
        warnings_truncated: false,
    }
}

#[cfg(test)]
mod lock_order_tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths; module-level exemption per rust-guidelines §Lints"
    )]
    use super::*;
    use std::time::Duration;

    /// Lock-order regression guard: the unified `edit` tool must acquire
    /// the per-target lock BEFORE the per-vault `mutation_lock` (target
    /// → vault order), matching every other mutating handler
    /// (`issue_update`, `issue_create`, ...). The vault → target order
    /// is the documented-forbidden inversion, deadlocking a concurrent
    /// same-target `edit` + `issue_update` (a task holding the vault
    /// lock waits on target A while another holds target A and waits on
    /// the vault lock).
    ///
    /// The proof is deterministic: hold the per-vault `mutation_lock`,
    /// then spawn the real `edit` handler for a target and poll whether
    /// it takes the target lock. In target → vault order the handler
    /// takes the target lock FIRST and then parks on the held vault lock,
    /// so the target lock is observed held. In the inverted vault → target
    /// order the handler parks on the held vault lock before ever touching
    /// the target lock, so the target lock is observed free — the
    /// deadlock this order prevents.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn edit_acquires_target_lock_before_mutation_lock() -> anyhow::Result<()> {
        let root = nask_core::test_support::scratch_path(format!(
            "nask-mcp-lock-order-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let server =
            NaskServer::with_vault(Vault::init(&root, "TEST")?).expect("server with vault");

        // Prime the per-target lock entry for the record (keyed by target
        // id); release it so the spawned edit can claim it.
        let target = "some-target".to_string();
        drop(server.target_lock(&target).await);

        // Hold the per-vault mutation lock for the whole test.
        let vault_guard = server.mutation_lock.lock().await;

        // Spawn the real `edit` handler for the same target. Its lock
        // acquisitions are the only part under test — a stale-version
        // body would fail the write, but it cannot even reach the write
        // while the vault lock is held.
        let server_for_edit = server.clone();
        let target_for_edit = target.clone();
        let edit_handle = tokio::spawn(async move {
            server_for_edit
                .edit(Parameters(EditArgs {
                    target: target_for_edit,
                    expect_version: Some("sha256:0000".to_string()),
                    operations: Vec::new(),
                    dry_run: true,
                    include_text: false,
                }))
                .await
        });

        // Poll the target lock: in the correct order the spawned edit owns
        // it (it took the target lock, then parked on the held vault
        // lock). If it is never observed held, the edit must have parked
        // on the vault lock first — the inversion.
        let entry = {
            let map = server.target_locks.lock().await;
            map.get(&target).expect("primed target lock").clone()
        };
        let mut observed_held = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if entry.clone().try_lock_owned().is_err() {
                // Held by the spawned edit: it got the target lock first.
                observed_held = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            observed_held,
            "edit did not take the target lock while the vault lock was held \
             (it must have acquired vault → target — the lock inversion)"
        );

        // Cleanup: stop the parked handler and release the vault lock.
        edit_handle.abort();
        drop(vault_guard);

        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}

#[cfg(test)]
mod edit_operations_tests {
    #![expect(
        clippy::expect_used,
        reason = "tests exercise failure paths; module-level exemption per rust-guidelines §Lints"
    )]
    use super::*;
    use serde_json::json;

    /// Parse one `operations` value through the real [`EditArgs`] boundary
    /// — the same `Parameters<T>` deserialization the MCP router runs.
    fn parse_operations(operations: &serde_json::Value) -> Result<Vec<serde_json::Value>, String> {
        serde_json::from_value::<EditArgs>(json!({
            "target": "TEST-abc123",
            "expect_version": "sha256:0000",
            "operations": operations,
        }))
        .map(|args| args.operations)
        .map_err(|error| error.to_string())
    }

    /// The primary contract: a proper JSON array still deserializes
    /// untouched.
    #[test]
    fn proper_array_parses_unchanged() {
        let operations = parse_operations(&json!([{"op": "item_add", "item": "i", "path": []}]))
            .expect("a proper array deserializes");
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0]["op"], "item_add");
    }

    /// Secondary defense: a JSON-encoded STRING of an array decodes to
    /// the same operations.
    #[test]
    fn string_encoded_array_decodes() {
        let encoded = json!([{"op": "item_add", "item": "i", "path": []}]).to_string();
        let operations =
            parse_operations(&json!(encoded)).expect("a JSON-encoded array decodes to operations");
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0]["op"], "item_add");
    }

    /// A lone op object is NOT tolerated — the rejection stays the
    /// sequence-oriented message clients observe.
    #[test]
    fn single_object_keeps_the_sequence_error() {
        let error = parse_operations(&json!({"op": "item_add", "item": "i"}))
            .expect_err("a lone object is not a sequence");
        assert!(
            error.contains("invalid type: map, expected a sequence"),
            "the map rejection stays sequence-oriented: {error}"
        );
    }

    /// A malformed encoded string fails loudly naming the decode
    /// failure, never silently.
    #[test]
    fn malformed_string_names_the_decode_failure() {
        let error =
            parse_operations(&json!("not json")).expect_err("a malformed encoded string rejects");
        assert!(
            error.contains("operations is a JSON-encoded string that does not decode")
                && error.contains("send a JSON array of operations"),
            "the decode failure must be named: {error}"
        );
    }
}

/// One per-file error row, with the reason the import refused the path.
fn import_error(input: &str, message: &str) -> DocImportFileResult {
    DocImportFileResult {
        path: input.to_string(),
        outcome: "error".to_string(),
        error: Some(message.to_string()),
        ..DocImportFileResult::empty()
    }
}

/// The wire shape of the ambiguity an imported entry's stem created.
fn stem_collision(collision: nask_core::doc::StemCollision) -> DocStemCollision {
    let resolves_citation = match collision.bare_spelling {
        nask_core::doc::BareSpelling::Ambiguous => None,
        nask_core::doc::BareSpelling::ResolvesCitation(id) => Some(id),
    };
    DocStemCollision {
        stem: collision.stem,
        candidates: collision
            .candidates
            .into_iter()
            .map(|candidate| DocStemCandidate {
                class: candidate.class.as_str().to_string(),
                reference: candidate.reference,
                escape: candidate.escape,
            })
            .collect(),
        resolves_citation,
    }
}
