// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Issue lifecycle tools: create, update (including linked-commit capture
//! on close), archive, and archive hydrate.
//!
//! Subtask listing is served by the unified
//! `elements(target, view: "subtask")` read, and the issue
//! listing by the unified `list` tool (the `tools::listing` module —
//! the issue-arm summary rendering lives there, over the shared core
//! `filter_issues`/`sort_issues`). `issue_update` carries the `subtask`
//! op: the tri-state CLI flags map to the wire `done` bool defaulting
//! true.

use nask_api::{
    ArchiveHydrateResult, IssueArchiveResult, IssueSummary, RollupProgress, SubtaskRollup,
};
use nask_core::{
    archive, author, hierarchy, issue, issue::Priority, subtask, template, vault::Vault,
    workflow::StatusMachine,
};
use rmcp::{
    ErrorData as McpError, Json, handler::server::wrapper::Parameters, schemars, tool, tool_router,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::{NaskServer, field_args, read_issue_on_disk};

// The `#[tool]`/`#[tool_router]` macros generate a public surface (router
// module + per-tool fns) that cannot carry rustdoc; the MCP-facing doc
// surface is the `#[tool(description = ...)]` strings instead.
#[allow(missing_docs)]
#[tool_router(router = issues_tools_router, vis = "pub(crate)")]
impl NaskServer {
    /// Create an issue file under issues/.
    #[tool(
        description = "Create an issue under issues/ from a bundled template or an explicit body, with type, parent, birth-state priority, and labels. Type and template are independent: a template named after a declared type infers that type when issue_type is omitted (template: \"epic\" creates type epic); an explicit issue_type overrides the inferred type while the template still renders; omitting template leaves the body empty unless body is given (issue_type: \"epic\" alone creates a bare epic; add template: \"epic\" for a filled typed body). Details: nask://guide/issues.",
        annotations(
            read_only_hint = false,
            idempotent_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn issue_create(
        &self,
        Parameters(args): Parameters<IssueCreateArgs>,
    ) -> Result<Json<IssueSummary>, crate::tools::ToolError> {
        if args.body.is_some() && args.template.is_some() {
            // Every tool-level failure rides the ONE envelope.
            return Err(crate::tools::ToolError::rejection(
                "body and template are mutually exclusive",
            ));
        }
        let machine = self
            .vault
            .type_machine()
            // ONE envelope on the issue/doc mutation family.
            .map_err(crate::tools::ToolError::rejection)?;
        // The shared template/type resolver: an
        // explicit issue_type wins; a template named after a declared
        // type infers it; type-adjacent undeclared names are loud.
        let issue_type = machine
            .resolve_issue_type(args.template.as_deref(), args.issue_type.as_deref())
            .map_err(crate::tools::ToolError::rejection)?;
        let body = match args.template.as_deref() {
            Some(name) => {
                let source = template::resolve_issue_template(&self.vault, name)
                    .map_err(crate::tools::ToolError::rejection)?;
                let ctx = template::ctx_for(&args.title, "", &issue::now_rfc3339());
                // A template frontmatter block is split off and never
                // rendered: issue frontmatter is owned by the issue
                // record.
                Some(
                    template::render_issue_template(&source, &ctx)
                        .map_err(crate::tools::ToolError::rejection)?,
                )
            }
            None => args.body.clone(),
        };
        // The create is a mutation: serialize it so two concurrent
        // creates with the same title cannot generate the same id and
        // clobber each other.
        let _guard = self.mutation_lock.lock().await;
        let fields = field_args(args.fields.as_ref())?;
        let issue = create_issue_on_disk(
            &self.vault,
            &args.title,
            body.as_deref(),
            &issue_type,
            args.parent.as_deref(),
            args.slug.as_deref(),
            args.project.as_deref(),
            args.priority,
            &args.label,
            &fields,
        )?;
        let pool = list_issues_with_archive(&self.vault)?;
        let hierarchy = hierarchy::build(&pool);
        let mut summary = summarize_issue(&issue, &machine, &hierarchy);
        // The produced artifact's findings ride the payload as bounded
        // warnings (the cheap set: schema, conformance, markdown rules)
        // instead of failing the write.
        if let Ok(path) = issue::find_issue_path(&self.vault, &issue.id) {
            summary.set_warnings(crate::tools::file_warnings(&self.vault, &path));
        }
        Ok(Json(summary))
    }

    /// Update an issue (type, status, priority, labels, body, parent,
    /// close, reopen).
    #[tool(
        description = "Update an issue: title, type, status, priority, labels, parent, body, close/reopen, or the subtask op; body replaces the whole Description container. Details: nask://guide/issues.",
        annotations(
            read_only_hint = false,
            idempotent_hint = false,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn issue_update(
        &self,
        Parameters(args): Parameters<IssueUpdateArgs>,
    ) -> Result<Json<IssueSummary>, crate::tools::ToolError> {
        // Per-target serialization: same-target mutations are ordered
        // by the target's lock before the per-vault lock (target →
        // vault order).
        let _target = self.target_lock(&args.id).await;
        let machine = self
            .vault
            .type_machine()
            .map_err(crate::tools::ToolError::rejection)?;
        let fallback_machine = self
            .vault
            .status_machine()
            .map_err(crate::tools::ToolError::rejection)?;
        // Read-modify-write on the issue file: hold the per-vault mutation
        // lock across the whole cycle so a concurrent tool call cannot
        // write a stale snapshot over this one.
        let _guard = self.mutation_lock.lock().await;
        // Validate the caller-supplied version before any
        // read-modify-write so a stale token surfaces loudly and never
        // silently overwrites a concurrent edit. The canonical writer
        // below re-validates under the per-issue lock.
        let mut issue = read_issue_on_disk(&self.vault, &args.id)?;
        issue::validate_issue_version_on_disk(
            &self.vault,
            &issue,
            args.expect_version.as_deref().unwrap_or(""),
        )
        .map_err(crate::tools::ToolError::rejection)?;
        let now = issue::now_rfc3339();
        if args.reopen.unwrap_or(false) {
            issue
                .reopen(&now)
                .map_err(crate::tools::ToolError::rejection)?;
        }
        // The read-back: an opted-in whole-container body write names
        // what it replaced, so capture the pre-write body here.
        let pre_body = issue.body.clone();
        if let Some(body) = args.body.as_deref() {
            issue
                .set_body(body, &now, args.allow_replace.unwrap_or(false))
                .map_err(crate::tools::ToolError::rejection)?;
        }
        if let Some(new_type) = args.issue_type.as_deref() {
            // Changing to a leaf type while children exist is rejected
            // (leaf types are child-only); the child count is
            // computed from the tree at mutation time (archived closed
            // children count too).
            let issues = list_issues_with_archive(&self.vault)?;
            let child_count = hierarchy::build(&issues).child_count(&issue.id);
            issue
                .set_type_checked(new_type, &now, &machine, child_count)
                .map_err(crate::tools::ToolError::rejection)?;
        }
        // Hierarchy reparenting after create — the
        // validations mirror `issue create --parent` (exists, not a
        // leaf type) plus self-parent and cycle safety; an empty string
        // clears the edge.
        if let Some(parent) = args.parent.as_deref() {
            issue::set_parent_checked(&self.vault, &mut issue, Some(parent), &now)
                .map_err(crate::tools::ToolError::rejection)?;
        }
        // Status transitions are validated against the issue's type
        // machine; an issue whose type is not in the vault's `types:`
        // map falls back to the vault's flat default machine.
        let status_machine: &StatusMachine = match machine.machine_for(&issue.r#type) {
            Ok(config) => config.status_machine(),
            Err(_) => &fallback_machine,
        };
        // The dependency close guard is the ONE seam every explicit
        // close runs through (`deps.close_gating`): a status write
        // (`close_guard::set_status`, which guards a write that lands on
        // `closed`) and the `close` arm below both evaluate it before any
        // mutation; the report-mode warning rides the summary's bounded
        // warnings.
        let mut close_warning = None;
        if let Some(status) = args.status.as_deref() {
            let parsed: issue::IssueStatus = status
                .parse()
                // ONE envelope on the issue/doc mutation family.
                .map_err(crate::tools::ToolError::rejection)?;
            close_warning = nask_core::close_guard::set_status(
                &self.vault,
                &mut issue,
                parsed,
                &now,
                status_machine,
                args.force.unwrap_or(false),
            )
            .map_err(crate::tools::ToolError::rejection)?;
        }
        if let Some(priority) = args.priority {
            issue.set_priority(priority, &now);
        }
        for label in &nask_core::issue::normalize_labels(&args.label)
            .map_err(crate::tools::ToolError::rejection)?
        {
            issue
                .add_label(label, &now)
                .map_err(crate::tools::ToolError::rejection)?;
        }
        for label in &args.remove_label {
            issue
                .remove_label(label, &now)
                .map_err(crate::tools::ToolError::rejection)?;
        }
        // The subtask op runs inside this update's RMW cycle, BEFORE a
        // same-call close so the close guard-rail sees the toggled
        // item. A no-op toggle (the item already carries the requested
        // state) mutates nothing — the write below then rewrites
        // byte-identical content and the version token stays the
        // caller's.
        if let Some(op) = &args.subtask {
            let SubtaskOp::Subtask {
                index,
                done,
                reason,
            } = op;
            let actor = author::resolve(&self.vault).map_err(crate::tools::ToolError::rejection)?;
            subtask::set_subtask(
                &mut issue,
                *index,
                *done,
                reason.as_deref(),
                &now,
                Some(&actor),
            )
            .map_err(crate::tools::ToolError::rejection)?;
        }
        if let Some(reason) = args.close.as_deref() {
            let force = args.force.unwrap_or(false);
            // The guarded close seam: evaluates the dependency guard
            // first, then runs the close.
            close_warning = nask_core::close_guard::close_issue(
                &self.vault,
                &mut issue,
                reason,
                &now,
                status_machine,
                force,
            )
            .map_err(crate::tools::ToolError::rejection)?;
            // Static capture (locked hybrid): populate `linked_commits`
            // from the dynamic query BEFORE the write, so the archived
            // record carries the commits. The gix walk runs on the
            // blocking pool (never on the async runtime) and through
            // the server's shared cache — repeated close captures with
            // an unchanged HEAD reuse the walk. The mutation lock stays
            // held across the spawn_blocking await: tokio Mutex guards
            // are Send and the blocking task never takes the lock, so
            // there is no deadlock, and the RMW stays serialized. The
            // vault/issue id are known before the lock, but the capture
            // must reflect the closed issue's id and the write must not
            // interleave — holding the guard keeps the semantics.
            let capture_vault = self.vault.clone();
            let capture_cache = Arc::clone(&self.linked_cache);
            let capture_id = issue.id.clone();
            let captured = tokio::task::spawn_blocking(move || {
                nask_core::git_links::capture_linked_commits_cached(
                    &capture_vault,
                    &capture_id,
                    &capture_cache,
                )
            })
            .await
            // A JoinError (task panic/cancel) is an
            // infrastructure failure — the protocol channel, not the
            // envelope; the readable message survives the reframe.
            .map_err(|join| {
                crate::tools::ToolError::Protocol(McpError::internal_error(
                    format!("git links task failed: {join}"),
                    None,
                ))
            })?;
            match captured {
                Ok((commits, _)) if !commits.is_empty() => {
                    issue.linked_commits = Some(commits);
                }
                // No repo / empty repo: nothing to capture — silent by
                // design (best-effort close capture).
                Ok(_)
                | Err(
                    nask_core::git_links::GitLinksError::Git(_)
                    | nask_core::git_links::GitLinksError::NoHead
                    | nask_core::git_links::GitLinksError::NotARepository { .. },
                ) => {}
                // Config bugs are user-visible and never silently
                // swallowed (stderr is the MCP log channel).
                Err(error) => eprintln!("nask: git links: {error}"),
            }
        }
        // `fields`: reserved keys are rejected, declared
        // field_types are checked, and every declared mandatory field
        // must be present after the update — nothing is written when
        // the enforcement fails.
        let fields = field_args(args.fields.as_ref())?;
        issue::apply_issue_fields(&self.vault, &mut issue.extra, &fields)
            .map_err(crate::tools::ToolError::rejection)?;
        // The canonical writer moves the file to its status subdir when the
        // status changed (state visible in `git status`); the checked
        // variant re-validates the caller-supplied version under the
        // per-issue lock so a concurrent writer that lands between the
        // outer preflight and the inner write surfaces as a stale-version
        // error instead of a lost update.
        //
        // The retitle runs at the write site so its slug scan sees the
        // directory the file lands in (a same-call status move included)
        // and the write sits inside the retitle's critical section; a
        // move without a retitle runs the placement entry, which settles
        // the destination slug directory's namespace under its lock.
        match args.title.as_deref() {
            Some(title) => issue::retitle_issue_checked(
                &self.vault,
                &mut issue,
                title,
                &now,
                args.expect_version.as_deref().unwrap_or(""),
            ),
            None => issue::write_issue_placed_checked(
                &self.vault,
                &mut issue,
                args.expect_version.as_deref().unwrap_or(""),
            ),
        }
        .map_err(crate::tools::ToolError::rejection)?;
        let pool = list_issues_with_archive(&self.vault)?;
        let hierarchy = hierarchy::build(&pool);
        // Read-back contract: summarize the RE-READ state so
        // the returned version token is the token of the persisted
        // bytes (a close compacts the file to the archive — the record
        // is re-read, never the pre-write memory).
        let issue_after = read_issue_on_disk(&self.vault, &args.id)?;
        let mut summary = summarize_issue(&issue_after, &machine, &hierarchy);
        // The produced artifact's findings ride the payload as bounded
        // warnings; the opted-in body write's replacement notice heads
        // the list, with the close guard's report-mode warning beside it
        // (a closed issue's markdown compacts, so the cheap set may be
        // empty while the guard warning still rides the payload).
        let live_path = issue::find_issue_path(&self.vault, &issue_after.id).ok();
        let mut bounded = match &live_path {
            Some(path) => crate::tools::file_warnings(&self.vault, path),
            None => nask_core::warning::BoundedWarnings::default(),
        };
        if let Some(warning) = &close_warning {
            bounded.prepend(warning.clone());
        }
        if let Some(path) = &live_path
            && let Some(warning) = nask_core::warning::body_replace_warning(
                &nask_core::graph::vault_relative_path(&self.vault, path),
                &pre_body,
                &issue_after.body,
            )
        {
            bounded.prepend(warning);
        }
        summary.set_warnings(bounded);
        Ok(Json(summary))
    }

    /// Compact already-closed issue markdown files into the JSONL closed
    /// archive.
    #[tool(
        description = "Compact closed issues into the JSONL archive (restorable); only closed issues are touched, dry_run plans without writing. Details: nask://guide/issues.",
        annotations(
            read_only_hint = false,
            idempotent_hint = true,
            destructive_hint = true,
            open_world_hint = false
        )
    )]
    async fn issue_archive(
        &self,
        Parameters(args): Parameters<IssueArchiveArgs>,
    ) -> Result<Json<IssueArchiveResult>, crate::tools::ToolError> {
        // `closed_only` is the explicit spelling of the only supported
        // scope (the mirror of the CLI flag); an explicit `false` asks
        // for a scope that does not exist and is refused loudly. The core
        // additionally refuses any non-closed NAMED issue.
        if args.closed_only == Some(false) {
            return Err(crate::tools::ToolError::rejection(
                "archive supports closed issues only (closed_only must be true or omitted)",
            ));
        }
        let dry_run = args.dry_run.unwrap_or(false);
        let ids = args.ids;
        // The archive append validates and rewrites the full log under a
        // blocking cross-process file lock — blocking work on the
        // blocking pool, with the per-vault mutation lock held across
        // the bridge (the `doctor_fix`/`vault_fmt` precedent; the
        // blocking task never takes the lock, so no deadlock is
        // reachable).
        let _guard = self.mutation_lock.lock().await;
        let vault = self.vault.clone();
        let report = tokio::task::spawn_blocking(move || {
            archive::archive_closed_issues(&vault, &ids, dry_run)
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("archive", &join))?
        .map_err(crate::tools::ToolError::rejection)?;
        Ok(Json(IssueArchiveResult {
            archived: report.archived,
            already_archived: report.already_archived,
            dry_run: report.dry_run,
        }))
    }

    /// Materialize archived issues back to markdown files from their
    /// parsed records.
    #[tool(
        description = "Materialize archived issues back to markdown; the record survives (the live file shadows it); if_missing no-ops, force overwrites. Details: nask://guide/issues.",
        annotations(
            read_only_hint = false,
            idempotent_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn archive_hydrate(
        &self,
        Parameters(args): Parameters<ArchiveHydrateArgs>,
    ) -> Result<Json<ArchiveHydrateResult>, crate::tools::ToolError> {
        if args.ids.is_empty() {
            return Err(crate::tools::ToolError::rejection(
                "hydrate requires at least one issue id",
            ));
        }
        let options = archive::HydrateOptions {
            force: args.force.unwrap_or(false),
            if_missing: args.if_missing.unwrap_or(false),
        };
        let dry_run = args.dry_run.unwrap_or(false);
        let ids = args.ids;
        // The hydrate reads archive records and writes materialized
        // files — blocking work on the blocking pool, with the per-vault
        // mutation lock held across the bridge (the `doctor_fix` /
        // `vault_fmt` precedent).
        let _guard = self.mutation_lock.lock().await;
        let vault = self.vault.clone();
        let report = tokio::task::spawn_blocking(move || {
            archive::hydrate_issues(&vault, &ids, &options, dry_run)
        })
        .await
        .map_err(|join| crate::tools::blocking_join_error("archive hydrate", &join))?
        .map_err(crate::tools::ToolError::rejection)?;
        Ok(Json(ArchiveHydrateResult::from_report(
            &self.vault,
            &report,
        )))
    }
}

// `doc_comment_list`, the frontmatter family, and the
// supersedes family consume their shared single-source params structs
// (`nask_core::params::*`) directly via `Parameters<T>` — no local Args
// duplicates.

/// Arguments for `issue_create` (mirrors `nask issue create`).
//
// Stays dual-defined — same transport divergence
// as [`DocCreateArgs`] (`--body-file` stdin/file rule + `--field
// KEY=VALUE` pairs on the CLI vs `body` + JSON-value `fields` map on
// the wire).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueCreateArgs {
    /// Issue title.
    pub title: String,
    /// Optional body for the ## Description section.
    #[serde(default)]
    pub body: Option<String>,
    /// Optional bundled issue template (Built-in templates: task, bug, feature, sub-issue, epic, chore, qa-review, security-review; served at nask://template/issues/{name}, guide at nask://guide/issues) or a user override in .nask/templates/issues/; mutually exclusive with body. template selects the body only and is independent of issue_type: a template named after a declared type infers that type when issue_type is omitted (template: "epic" creates type epic); an explicit issue_type overrides the inferred type while the template still renders; a template not named after a declared type leaves the type at the vault default. Omitting template leaves the body empty unless body is given (issue_type: "epic" alone creates a bare epic; add template: "epic" for a filled typed body). Unknown names error loudly.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub template: Option<String>,
    /// Issue type (one of the vault's configured types:; defaults to the type inferred from the template name when that name is a declared type, else the vault default, task). issue_type sets the type only and does not select a template (doc_create's doc_type selects the template to render; issue_type does not): an explicit value overrides the inferred type while template still renders the body, so issue_type: "epic" alone creates a bare epic and issue_type: "epic" with template: "epic" creates a filled typed body. Unknown types error listing the valid types.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub issue_type: Option<String>,
    /// Parent issue id (hierarchy link). The parent must exist and must not be a leaf-type issue (a type declared child-only, for example the default sub-issue, whose own parent is required); the vault's issue-type map is described in nask://guide/issues and nask://config/issue-types.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub parent: Option<String>,
    /// Stable filename slug: overrides the auto-derived slug from the title; sanitized and must be unique within the status dir.
    #[serde(default)]
    pub slug: Option<String>,
    /// Project name: required when projects: is configured in nask.yaml; must be a known project name.
    #[serde(default)]
    pub project: Option<String>,
    /// Birth-state priority (High, Medium, Low, or PriorityUnassigned; default: PriorityUnassigned): the issue is born with the value in its frontmatter — no update history entry is written. A value outside the set errors loudly.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub priority: Option<Priority>,
    /// Birth-state labels (a single string or a list, mirroring issue_update's label): the issue is born with them — no update history entries are written. Values are trimmed, must be non-empty, and duplicates collapse.
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub label: Vec<String>,
    /// Extra frontmatter fields keyed by name (the CLI's repeatable --field KEY=VALUE); values use JSON scalar semantics. Reserved keys (the fixed issue core) are rejected loudly; declared issue_fields: mandatory fields must all be present; undeclared keys pass through.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub fields: Option<std::collections::BTreeMap<String, serde_json::Value>>,
}

// Shared deserializer + remaining dual-defined wire args. The tool RESULT
// DTOs live in nask-api so both frontends serialize one definition.
// ---------------------------------------------------------------------------

/// Deserialize a field that accepts either a single JSON string or a list of
/// strings — MCP clients pass repeated-flag values both ways.
pub(crate) fn deserialize_string_or_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct StringOrVec;

    impl<'de> serde::de::Visitor<'de> for StringOrVec {
        type Value = Vec<String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a string or a list of strings")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(vec![value.to_string()])
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut out = Vec::new();
            while let Some(item) = seq.next_element::<String>()? {
                out.push(item);
            }
            Ok(out)
        }
    }

    deserializer.deserialize_any(StringOrVec)
}

/// Arguments for `issue_update` (mirrors `nask issue update`).
//
// Stays dual-defined: the wire carries `label` /
// `remove_label` as string-or-vec, `reopen`/`force` as tri-state
// `Option<bool>`, and `fields` as a JSON-value map; the CLI carries
// repeatable plain flags plus `--field KEY=VALUE` pairs with YAML
// scalar semantics. Unifying drifts the wire or the flag UX.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueUpdateArgs {
    /// Issue id.
    //
    // The `target` alias — read/edit/elements name the
    // subject `target`; `id` stays canonical on the wire.
    #[serde(alias = "target")]
    pub id: String,
    /// Expect-version token for the issue's current bytes (the update class is MANDATORY — no internal fresh-version substitution; a supplied token is compared against the current bytes and a stale one is rejected with the current token). The wire field is OPTIONAL so an omitted token reaches the typed precondition_required envelope, never a deserialize transport error.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub expect_version: Option<String>,
    /// New issue type (Jira's "move" pattern): the current status is re-validated against the new type's machine and the change is rejected with the allowed targets when it is not reachable.
    #[serde(default)]
    pub issue_type: Option<String>,
    /// New status. The valid set and the allowed transitions come from this vault's status machine: the simple default accepts open, in_progress, blocked, and deferred, plus the closed exit; an FSM vault adds review, needs_changes, fix, re_review, and integrate. A transition error lists the allowed targets. See the workflow walk-through in nask://guide/issues and the status keys in nask://config/workflows.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub status: Option<String>,
    /// Set or clear the parent issue (hierarchy link): the parent must exist (id aliases resolve to the canonical id, which is stored) and must not be a leaf-type or trashed issue; the edge must not form a cycle. An empty string clears a non-leaf issue's edge (the CLI --parent ""); clearing a leaf-type issue's parent is rejected (leaf types require a parent).
    #[serde(default)]
    pub parent: Option<String>,
    /// New issue title. The filename slug is regenerated from the new title with the create path's rules (lowercase ASCII alphanumerics and hyphens, truncated; a collision within the status directory gets a -2, -3, … suffix) and the file moves to the new slug within its status directory, so a SLUG-MISMATCH finding left by a hand-edited title clears. A slug pinned at create time (slug) does not persist across a retitle — the regenerated slug replaces it.
    #[serde(default)]
    pub title: Option<String>,
    /// Replace the whole ## Description content container with this content: a leading ## Description heading is normalized away and empty clears the container; every sibling section inside the container (for example ## Context or ## Subtasks) is destroyed. Frontmatter, ## History, and ## Comments are the only protected regions. Refused unless allow_replace is true. Requires a version token.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub body: Option<String>,
    /// Confirm the wholesale replacement: body replaces the whole ## Description content container and destroys every sibling section inside it; without this opt-in the write is refused. force bypasses the close guard-rail only — a separate axis.
    #[serde(default)]
    pub allow_replace: Option<bool>,
    /// New priority (High, Medium, Low, or PriorityUnassigned).
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub priority: Option<Priority>,
    /// Add a label (repeatable; a single string or a list).
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    pub label: Vec<String>,
    /// Remove a label (repeatable; a single string or a list).
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    pub remove_label: Vec<String>,
    /// Close the issue with a single-line reason.
    #[serde(default)]
    pub close: Option<String>,
    /// Reopen a closed issue.
    #[serde(default)]
    pub reopen: Option<bool>,
    /// Bypass the close guard-rail: allow closing with unchecked ## Subtasks items (mirrors issue update --force).
    #[serde(default)]
    pub force: Option<bool>,
    /// Toggle one ## Subtasks checklist item: {"op": "subtask", "index": <1-based>, "done": <bool, default true>, "reason": "..."}. Applies inside this update's versioned write, before a same-call close. The op carries no item text: the checklist item is seeded by the issue template (or the body), and index 1 on a section-less issue creates an empty item.
    #[serde(default)]
    pub subtask: Option<SubtaskOp>,
    /// Extra frontmatter fields keyed by name (the CLI's repeatable --field KEY=VALUE); values use JSON scalar semantics. Reserved keys are rejected loudly; declared issue_fields: mandatory fields must all be present after the update; undeclared keys pass through.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub fields: Option<std::collections::BTreeMap<String, serde_json::Value>>,
}

/// Arguments for `issue_archive` (mirrors `nask issue archive`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueArchiveArgs {
    /// Issue ids to archive (default: every closed issue). A named issue that is not closed is refused loudly. Accepts a single string or a list.
    #[serde(default, deserialize_with = "deserialize_string_or_vec")]
    pub ids: Vec<String>,
    /// Archive closed issues only — the default and only supported scope; false is refused loudly.
    #[serde(default)]
    pub closed_only: Option<bool>,
    /// List what would compact (ids in archived) without writing.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

/// Arguments for `archive_hydrate` (mirrors `nask vault archive
/// hydrate`).
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchiveHydrateArgs {
    /// Issue ids to hydrate (at least one). Accepts a single string or a list.
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub ids: Vec<String>,
    /// Overwrite a live file (through the canonical writer) and bypass the archive.hydrate_statuses policy gate.
    #[serde(default)]
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub force: Option<bool>,
    /// Skip ids whose live file already exists (a bulk re-run no-op).
    #[serde(default)]
    pub if_missing: Option<bool>,
    /// Plan the hydrate without writing anything.
    #[serde(default)]
    pub dry_run: Option<bool>,
}

/// The subtask checklist op of issue_update. The subtask op value is a stable wire identifier — renames are breaking changes.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
#[expect(
    clippy::doc_markdown,
    reason = "model-facing schema text is plain prose with no markdown backticks"
)]
pub enum SubtaskOp {
    /// Toggle one ## Subtasks item by 1-based index.
    Subtask {
        /// 1-based index within ## Subtasks; index 1 on a section-less issue creates the section (with an empty item — the op carries no item text).
        index: usize,
        /// Check the subtask (- [x]); defaults to true.
        #[serde(default = "default_done")]
        done: bool,
        /// Reason recorded in the issue History; must not be empty.
        #[serde(default)]
        reason: Option<String>,
    },
}

const fn default_done() -> bool {
    true
}
/// The hierarchy/rollup pool: markdown issues plus archived closed
/// records, so compacted children still count as closed.
pub(crate) fn list_issues_with_archive(
    vault: &Vault,
) -> Result<Vec<issue::Issue>, crate::tools::ToolError> {
    issue::list_issues_with_archive(vault).map_err(crate::tools::ToolError::rejection)
}

/// Create an issue file under `issues/<initial>/` and return the parsed
/// result, delegating type/parent validation to
/// `issue::create_issue_full_with_fields`.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the core create_issue_full_with_fields signature (7 create params + fields); a struct would churn every call site"
)]
fn create_issue_on_disk(
    vault: &Vault,
    title: &str,
    body: Option<&str>,
    issue_type: &str,
    parent: Option<&str>,
    slug: Option<&str>,
    project: Option<&str>,
    priority: Option<Priority>,
    labels: &[String],
    fields: &[(String, serde_yaml::Value)],
) -> Result<issue::Issue, crate::tools::ToolError> {
    if title.trim().is_empty() {
        return Err(crate::tools::ToolError::rejection(
            "issue title must not be empty",
        ));
    }
    issue::create_issue_full_with_fields(
        vault, title, body, issue_type, parent, slug, project, priority, labels, fields,
    )
    .map_err(crate::tools::ToolError::rejection)
}

/// Summarize an issue, with hierarchy fields computed from the machine
/// and the full issue set (child count; children progress for
/// `done_when_children_done` types).
pub(crate) fn summarize_issue(
    parsed: &issue::Issue,
    machine: &nask_core::workflow::TypeMachine,
    hierarchy: &hierarchy::Hierarchy,
) -> IssueSummary {
    IssueSummary {
        id: parsed.id.clone(),
        title: parsed.title.clone(),
        r#type: parsed.r#type.clone(),
        parent: parsed.parent.clone(),
        child_count: hierarchy.child_count(&parsed.id),
        progress: hierarchy::rollup_for(hierarchy, parsed, machine).map(|rollup| RollupProgress {
            done: rollup.closed,
            total: rollup.total,
        }),
        status: parsed.status.to_string(),
        priority: parsed.priority,
        labels: parsed.labels.clone(),
        created_at: parsed.created_at.clone(),
        updated_at: parsed.updated_at.clone(),
        subtasks: subtask::subtasks(&parsed.body).map(|items| SubtaskRollup {
            done: items.len() - subtask::unchecked_count(&items),
            total: items.len(),
        }),
        // Read-back contract: the SHA-256 token of the
        // issue's current rendered bytes.
        version: parsed.version(),
        warnings: Vec::new(),
        warnings_count: 0,
        warnings_truncated: false,
    }
}
