// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The per-class policy matrix.
//!
//! One table per surface family — every registry surface carries its
//! mutation-freshness class, and the classes are DATA both frontends and
//! their guards consume:
//!
//! - [`MCP_POLICY`]: every router tool (`NaskServer::tool_router()`).
//! - [`CLI_POLICY`]: every CLI leaf (the clap tree: `PARITY` cli paths
//!   plus `CLI_ONLY`).
//! - [`EDIT_OP_POLICY`]: every unified-`edit` operation (element ops,
//!   coordinate splices, `search_replace`) — the op-level split the
//!   surface-level mode-dependent row delegates to.
//!
//! The tables are the single source of truth; the live registries are the
//! check. `crates/nask-mcp/tests/policy_matrix_test.rs` asserts the
//! PARTITION — the union of matrix rows equals each live registry set, so
//! a new mutating tool or CLI path with no policy row fails the guard
//! instead of silently passing — and that every row's class matches the
//! surface's actual wiring (the version-token field, the anchor-only
//! opt-out field, and on the MCP side the registry's own `read_only_hint`
//! annotation).
//!
//! The op half is ROW-DRIVEN: every element-op row's class is compared
//! against the op's live
//! [`nask_core::element_ops::ElementOp::guard_class`] — mode-dependent
//! rows through [`MODE_DEPENDENT_SPLITS`] — so a falsified matrix row
//! fails the guard instead of passing silently. Porcelain CLI rows are
//! bound to their desugared op rows through [`CLI_OP_LINKS`], and the
//! structural rows (the four coordinate splices and `search_replace`)
//! carry their ledger classes pinned against the live schema's
//! opt-out field, with their runtime behaviour covered by the
//! transport-equivalence policy matrix.
//!
//! `mutates` is not a judgment call: it is derived from the class row
//! ([`PolicyClass::mutates`]), and the MCP side is additionally bound to
//! the registry annotation. `destructive` (the [`crate::gating::TOOL_ANNOTATIONS`]
//! boolean) is a different axis and never substitutes for mutability:
//! `issue_create`, `issue_update` and `restore` are mutating with
//! `destructive = false`.

/// The guard class of one surface or one `edit` operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolicyClass {
    /// No mutation: the surface only reads vault or derived state.
    ReadOnly,
    /// Whole-object writes, coordinate splices, index-addressed ops, the
    /// set/remove family, lifecycle ops, multi-entity writes: the
    /// expect-version token is MANDATORY (`GuardClass::Mandatory`).
    Mandatory,
    /// The relaxed append/insert classes: the token is optional (a
    /// supplied token is still enforced); absence proceeds through the
    /// internal in-call CAS read-modify-write.
    OptionalHonoured,
    /// A class that depends on the operation payload (op-level rows: an
    /// append-mode `codeblock_add`/`details_add` is relaxed, the
    /// index-addressed form stays mandatory; an anchored `line_insert` is
    /// relaxed, the line-number form stays mandatory).
    ModeDependent,
    /// The unified `edit` SURFACE (the MCP `edit` tool and the CLI `edit`
    /// leaf only): the class delegates to the operation table, and the
    /// surface exposes the `search_replace` anchor-only opt-out field
    /// (`--anchor-only` / `anchor_only`).
    UnifiedEdit,
    /// The anchored-replace class (`search_replace`): the token is
    /// mandatory by default, with the anchor-only opt-out available on
    /// the call. Distinct from [`Self::UnifiedEdit`]
    /// (a surface that delegates per op): this is the OP's own class, so
    /// `edit_op_class("search_replace")` never reports a surface class.
    AnchoredReplace,
    /// A named exemption: create paths (a fresh artifact IS the version),
    /// `restore` (reversal of an already-tokened delete over immutable
    /// snapshots), `doc import`'s fresh-conversion path, the register
    /// record patch, or the token-free bulk class.
    Exempt(Exemption),
    /// A local interactive surface (`$EDITOR`): the editor owns the
    /// write, so no transport-level token applies.
    Interactive,
    /// Host tooling that never touches vault content (completions, the
    /// MCP server launcher, the editor schema) — policy-irrelevant but
    /// explicitly listed so the partition stays complete.
    HostTooling,
}

/// The named exemption families of the guard contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Exemption {
    /// Create paths: no prior version exists, the fresh artifact IS the
    /// version.
    Create,
    /// `restore`: reverses an already-tokened delete over immutable
    /// full-snapshot trash records.
    Restore,
    /// `doc import`: a foreign file is converted in place; the overwrite
    /// path carries its per-path token separately, so the surface still
    /// exposes the expect-version field.
    Import,
    /// The token-free bulk class: idempotent, per-file CAS.
    Bulk,
    /// The register record patch's removal half (`doc unmanage`): one
    /// independent record in the vault's own configuration, removed by
    /// literal key. There is no prior version to bind — the patch cannot
    /// clobber a record it did not address — so the surface exposes no
    /// expect-version field. The add half is the register route of
    /// `doc import`, which rides [`Exemption::Import`] because its
    /// docs-tree sibling exposes the field for the overwrite path.
    Register,
}

/// Which registry family a policy row was written for — the guard reports
/// drift per family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicySurface {
    /// An MCP router tool.
    Mcp,
    /// A CLI leaf path (the clap tree).
    Cli,
    /// A unified-`edit` operation (element op, coordinate splice,
    /// `search_replace`).
    EditOp,
}

impl PolicyClass {
    /// Whether a surface under this class mutates vault content.
    ///
    /// This is the DATA-level `mutates` column the partition check reads:
    /// read-only and host-tooling rows do not mutate; every other class
    /// (including every exemption) does.
    #[must_use]
    pub const fn mutates(self) -> bool {
        !matches!(self, Self::ReadOnly | Self::HostTooling)
    }

    /// Whether a surface under this class exposes the expect-version
    /// guard field at its boundary.
    ///
    /// The guarded classes always take it — presence, never requiredness:
    /// the wire field is optional on every mutating surface and the CLI
    /// empty-token convention makes argv-optional flags
    /// carry mandatory classes (`doc/rename` is the worked example), so
    /// requiredness cannot discriminate classes on either transport.
    /// `doc import` exposes it for the overwrite path; the remaining
    /// classes (read-only, host tooling, interactive, the token-free
    /// exemptions) do not.
    #[must_use]
    pub const fn exposes_expect_version(self) -> bool {
        matches!(
            self,
            Self::Mandatory
                | Self::OptionalHonoured
                | Self::ModeDependent
                | Self::UnifiedEdit
                | Self::AnchoredReplace
                | Self::Exempt(Exemption::Import)
        )
    }

    /// Whether a surface under this class exposes the `search_replace`
    /// anchor-only opt-out field.
    #[must_use]
    pub const fn exposes_anchor_opt_out(self) -> bool {
        matches!(self, Self::UnifiedEdit | Self::AnchoredReplace)
    }

    /// Map an op-level [`nask_core::mutation::GuardClass`] onto the
    /// matrix class vocabulary. The anchor-only runtime class is the
    /// opted-in form of the anchored-replace op, so it maps onto
    /// [`Self::AnchoredReplace`] — never onto the surface class.
    #[must_use]
    pub const fn of_guard(guard: nask_core::mutation::GuardClass) -> Self {
        match guard {
            nask_core::mutation::GuardClass::Mandatory => Self::Mandatory,
            nask_core::mutation::GuardClass::OptionalHonoured => Self::OptionalHonoured,
            nask_core::mutation::GuardClass::AnchorOnly => Self::AnchoredReplace,
        }
    }
}

/// One policy-matrix row: the surface identity plus its class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyRow {
    /// The surface name: an MCP tool name, a `cli/path`, or an `edit` op
    /// tag.
    pub surface: &'static str,
    /// The guard class of the surface.
    pub class: PolicyClass,
}

/// Build a row (const-friendly shorthand for the tables).
const fn row(surface: &'static str, class: PolicyClass) -> PolicyRow {
    PolicyRow { surface, class }
}

/// The MCP router-tool policy matrix: every tool `NaskServer::tool_router()`
/// registers, one row each (23 rows, sorted by name).
///
/// The guard asserts this set equals the live registry's names — a tool
/// added, removed, or renamed without a row update fails.
pub const MCP_POLICY: &[PolicyRow] = &[
    // The operator archive hydrate verb: materializes an archived record
    // back to markdown from the parsed record — a projection over
    // immutable records (no caller token; returns the live file's
    // read-back token), so the restore exemption applies rather than the
    // bulk class.
    row("archive_hydrate", PolicyClass::Exempt(Exemption::Restore)),
    // The ONE comments surface: `list`/`show` read, `add` is the relaxed
    // append class, `update` replaces existing content (mandatory) — the
    // class depends on the op payload.
    row("comments", PolicyClass::ModeDependent),
    row("config", PolicyClass::ReadOnly),
    row("config_set", PolicyClass::Mandatory),
    row("delete", PolicyClass::Mandatory),
    row("doc_create", PolicyClass::Exempt(Exemption::Create)),
    row("doc_import", PolicyClass::Exempt(Exemption::Import)),
    row("doc_rename", PolicyClass::Mandatory),
    // The doctor repair catalogue: per-file canonical writes behind the
    // repair taxonomy, no caller-held artifact — the token-free bulk
    // class shape.
    row("doctor_fix", PolicyClass::Exempt(Exemption::Bulk)),
    row("edit", PolicyClass::UnifiedEdit),
    // The operator archive verb: idempotent compaction of already-closed
    // records (the token-free bulk class).
    row("issue_archive", PolicyClass::Exempt(Exemption::Bulk)),
    row("issue_create", PolicyClass::Exempt(Exemption::Create)),
    row("issue_update", PolicyClass::Mandatory),
    row("list", PolicyClass::ReadOnly),
    row("elements", PolicyClass::ReadOnly),
    row("read", PolicyClass::ReadOnly),
    // Derived-state maintenance only (the token-free bulk class).
    row("reindex", PolicyClass::Exempt(Exemption::Bulk)),
    row("resource_get", PolicyClass::ReadOnly),
    row("restore", PolicyClass::Exempt(Exemption::Restore)),
    row("search", PolicyClass::ReadOnly),
    row("validate", PolicyClass::ReadOnly),
    // The fix-based formatter: idempotent per-file writes behind the
    // token-free bulk class (the per-file compare-and-swap is the
    // concurrency control).
    row("vault_fmt", PolicyClass::Exempt(Exemption::Bulk)),
    row("vault_info", PolicyClass::ReadOnly),
];

/// The CLI leaf policy matrix: every leaf of the clap tree (the `PARITY`
/// cli paths plus every `CLI_ONLY` path — 112 rows, sorted by path).
///
/// Porcelain verbs route through the same core seam as their MCP pair;
/// their class rows must agree with the pair's row (the guard checks
/// pair equality per `PARITY` row).
pub const CLI_POLICY: &[PolicyRow] = &[
    // ── Read-only leaves ─────────────────────────────────────────────
    row("config/check", PolicyClass::ReadOnly),
    row("config/effective", PolicyClass::ReadOnly),
    row("config/get", PolicyClass::ReadOnly),
    row("config/list", PolicyClass::ReadOnly),
    row("config/where", PolicyClass::ReadOnly),
    row("doc/category/get", PolicyClass::ReadOnly),
    row("doc/codeblock/list", PolicyClass::ReadOnly),
    row("doc/comment/list", PolicyClass::ReadOnly),
    row("doc/comment/show", PolicyClass::ReadOnly),
    row("doc/details/list", PolicyClass::ReadOnly),
    row("doc/frontmatter/get", PolicyClass::ReadOnly),
    row("doc/frontmatter/list", PolicyClass::ReadOnly),
    row("doc/links", PolicyClass::ReadOnly),
    row("doc/link/list", PolicyClass::ReadOnly),
    row("doc/list", PolicyClass::ReadOnly),
    row("doc/query", PolicyClass::ReadOnly),
    row("doc/read", PolicyClass::ReadOnly),
    row("doc/related/list", PolicyClass::ReadOnly),
    row("doc/section/read", PolicyClass::ReadOnly),
    row("doc/show", PolicyClass::ReadOnly),
    row("doc/supersedes/list", PolicyClass::ReadOnly),
    row("doc/table/rows", PolicyClass::ReadOnly),
    row("doc/toc", PolicyClass::ReadOnly),
    row("doc/wikilink/list", PolicyClass::ReadOnly),
    row("issue/comment/list", PolicyClass::ReadOnly),
    row("issue/comment/show", PolicyClass::ReadOnly),
    row("issue/deps/list", PolicyClass::ReadOnly),
    row("issue/links", PolicyClass::ReadOnly),
    row("issue/list", PolicyClass::ReadOnly),
    row("issue/query", PolicyClass::ReadOnly),
    row("issue/read", PolicyClass::ReadOnly),
    row("issue/ready", PolicyClass::ReadOnly),
    row("issue/related/list", PolicyClass::ReadOnly),
    row("issue/show", PolicyClass::ReadOnly),
    row("issue/supersedes/list", PolicyClass::ReadOnly),
    row("issue/subtask/list", PolicyClass::ReadOnly),
    row("read", PolicyClass::ReadOnly),
    row("resource/get", PolicyClass::ReadOnly),
    row("search", PolicyClass::ReadOnly),
    row("vault/archive/inspect", PolicyClass::ReadOnly),
    row("vault/archive/list", PolicyClass::ReadOnly),
    row("vault/archive/verify", PolicyClass::ReadOnly),
    row("vault/index/status", PolicyClass::ReadOnly),
    row("vault/info", PolicyClass::ReadOnly),
    row("vault/lint", PolicyClass::ReadOnly),
    row("vault/overview", PolicyClass::ReadOnly),
    // The CLI-only listing porcelain over the served resource listing —
    // read-only by construction.
    row("vault/resources/list", PolicyClass::ReadOnly),
    row("vault/validate", PolicyClass::ReadOnly),
    // ── Mandatory leaves ─────────────────────────────────────────────
    row("config/set", PolicyClass::Mandatory),
    row("config/unset", PolicyClass::Mandatory),
    row("delete", PolicyClass::Mandatory),
    row("doc/category/set", PolicyClass::Mandatory),
    row("doc/codeblock/edit", PolicyClass::Mandatory),
    row("doc/codeblock/remove", PolicyClass::Mandatory),
    row("doc/delete", PolicyClass::Mandatory),
    row("doc/details/edit", PolicyClass::Mandatory),
    row("doc/details/remove", PolicyClass::Mandatory),
    row("doc/frontmatter/remove", PolicyClass::Mandatory),
    row("doc/frontmatter/set", PolicyClass::Mandatory),
    row("doc/frontmatter/set-json", PolicyClass::Mandatory),
    row("doc/link/edit", PolicyClass::Mandatory),
    row("doc/link/remove", PolicyClass::Mandatory),
    row("doc/line/remove", PolicyClass::Mandatory),
    row("doc/line/replace", PolicyClass::Mandatory),
    row("doc/related/remove", PolicyClass::Mandatory),
    row("doc/rename", PolicyClass::Mandatory),
    row("doc/section/delete", PolicyClass::Mandatory),
    row("doc/section/move", PolicyClass::Mandatory),
    row("doc/supersedes/add", PolicyClass::Mandatory),
    row("doc/supersedes/remove", PolicyClass::Mandatory),
    row("doc/table/insert-column", PolicyClass::Mandatory),
    row("doc/wikilink/edit", PolicyClass::Mandatory),
    row("doc/wikilink/remove", PolicyClass::Mandatory),
    row("issue/delete", PolicyClass::Mandatory),
    row("issue/deps/add", PolicyClass::Mandatory),
    row("issue/deps/remove", PolicyClass::Mandatory),
    row("issue/related/remove", PolicyClass::Mandatory),
    row("issue/supersedes/add", PolicyClass::Mandatory),
    row("issue/supersedes/remove", PolicyClass::Mandatory),
    row("issue/subtask/set", PolicyClass::Mandatory),
    row("issue/update", PolicyClass::Mandatory),
    // ── Token-optional append/insert leaves ─────────────────────────
    row("doc/callout/add", PolicyClass::OptionalHonoured),
    row("doc/comment/add", PolicyClass::OptionalHonoured),
    row("doc/item/add", PolicyClass::OptionalHonoured),
    row("doc/link/add", PolicyClass::OptionalHonoured),
    row("doc/related/add", PolicyClass::OptionalHonoured),
    row("doc/section/add", PolicyClass::OptionalHonoured),
    row("doc/table/insert-row", PolicyClass::OptionalHonoured),
    row("doc/wikilink/add", PolicyClass::OptionalHonoured),
    row("issue/comment/add", PolicyClass::OptionalHonoured),
    row("issue/related/add", PolicyClass::OptionalHonoured),
    // ── Mode-dependent / unified-edit leaves ─────────────────────────
    // The append-mode adds and the anchored insert delegate to their op
    // rows (append/anchored relaxed, indexed/line-number mandatory).
    row("doc/codeblock/add", PolicyClass::ModeDependent),
    row("doc/details/add", PolicyClass::ModeDependent),
    row("doc/line/insert", PolicyClass::ModeDependent),
    // The unified edit leaf: per-op classes plus the search_replace
    // anchor-only opt-out.
    row("edit", PolicyClass::UnifiedEdit),
    // ── Exempt leaves ────────────────────────────────────────────────
    row("doc/create", PolicyClass::Exempt(Exemption::Create)),
    row("doc/import", PolicyClass::Exempt(Exemption::Import)),
    // The register record patch's removal half: one independent record in
    // the vault's own configuration, removed by literal key.
    row("doc/unmanage", PolicyClass::Exempt(Exemption::Register)),
    // Repairing inbound links after a user-made move: token-free bulk with
    // per-file CAS (the source tokens are the CAS; no single target token).
    row("doc/repair-links", PolicyClass::Exempt(Exemption::Bulk)),
    row("init", PolicyClass::Exempt(Exemption::Create)),
    row("issue/archive", PolicyClass::Exempt(Exemption::Bulk)),
    row("issue/create", PolicyClass::Exempt(Exemption::Create)),
    row("restore", PolicyClass::Exempt(Exemption::Restore)),
    row(
        "vault/archive/hydrate",
        PolicyClass::Exempt(Exemption::Restore),
    ),
    row("vault/doctor/fix", PolicyClass::Exempt(Exemption::Bulk)),
    row("vault/fmt", PolicyClass::Exempt(Exemption::Bulk)),
    row("vault/index/rebuild", PolicyClass::Exempt(Exemption::Bulk)),
    // ── Local interactive / host tooling ─────────────────────────────
    row("completion", PolicyClass::HostTooling),
    row("config/edit", PolicyClass::Interactive),
    row("config/schema", PolicyClass::HostTooling),
    row("doc/edit", PolicyClass::Interactive),
    row("issue/edit", PolicyClass::Interactive),
    row("mcp", PolicyClass::HostTooling),
];

/// The unified-`edit` operation policy matrix: every operation of the
/// `edit` surface, one row per wire tag.
///
/// The guard asserts this set equals the live `ElementOp` discriminator
/// set (read from the edit tool's schema `$defs/ElementOp/oneOf`) plus
/// the four coordinate splices and `search_replace`, and that each
/// element-op row's class equals the op's runtime
/// [`nask_core::element_ops::ElementOp::guard_class`] in every form the
/// op admits (append vs indexed, anchored vs line-number).
pub const EDIT_OP_POLICY: &[PolicyRow] = &[
    // Coordinate splices: token mandatory (the whole-object/splice
    // classes).
    row("splice:insert", PolicyClass::Mandatory),
    row("splice:update", PolicyClass::Mandatory),
    row("splice:replace", PolicyClass::Mandatory),
    row("splice:delete", PolicyClass::Mandatory),
    // The anchored-replace class: the token is mandatory by default,
    // with the anchor-only opt-out available on the call.
    row("search_replace", PolicyClass::AnchoredReplace),
    // Element ops (grouped by family).
    row("frontmatter_set", PolicyClass::Mandatory),
    row("frontmatter_set_json", PolicyClass::Mandatory),
    row("frontmatter_remove", PolicyClass::Mandatory),
    row("category_set", PolicyClass::Mandatory),
    row("link_add", PolicyClass::OptionalHonoured),
    row("link_edit", PolicyClass::Mandatory),
    row("link_remove", PolicyClass::Mandatory),
    row("wikilink_add", PolicyClass::OptionalHonoured),
    row("wikilink_edit", PolicyClass::Mandatory),
    row("wikilink_remove", PolicyClass::Mandatory),
    row("section_add", PolicyClass::OptionalHonoured),
    row("section_move", PolicyClass::Mandatory),
    row("section_delete", PolicyClass::Mandatory),
    row("table_insert_row", PolicyClass::OptionalHonoured),
    row("table_insert_column", PolicyClass::Mandatory),
    row("item_add", PolicyClass::OptionalHonoured),
    row("callout_add", PolicyClass::OptionalHonoured),
    // `codeblock_add` / `details_add`: append mode is relaxed, the
    // index-addressed form stays mandatory (mode-dependent rows).
    row("codeblock_add", PolicyClass::ModeDependent),
    row("codeblock_edit", PolicyClass::Mandatory),
    row("codeblock_remove", PolicyClass::Mandatory),
    row("details_add", PolicyClass::ModeDependent),
    row("details_edit", PolicyClass::Mandatory),
    row("details_remove", PolicyClass::Mandatory),
    row("related_add", PolicyClass::OptionalHonoured),
    row("related_remove", PolicyClass::Mandatory),
    row("supersedes_add", PolicyClass::Mandatory),
    row("supersedes_remove", PolicyClass::Mandatory),
    row("deps_add", PolicyClass::Mandatory),
    row("deps_remove", PolicyClass::Mandatory),
    // The comment-write pair (`comment_add` / `comment_update`) is NOT an
    // edit-wire op: comment content is written through the `comments`
    // tool alone, whose surface row carries the mode-dependent class.
    // The ops remain internal seams for the tool and the CLI porcelain.
    // `line_insert`: an anchored insert is relaxed, the line-number form
    // is a coordinate splice (mode-dependent). `line_replace` /
    // `line_remove` stay mandatory.
    row("line_insert", PolicyClass::ModeDependent),
    row("line_replace", PolicyClass::Mandatory),
    row("line_remove", PolicyClass::Mandatory),
];

/// The class of one `edit` operation by wire tag, when the matrix knows
/// it.
///
/// For element ops this is the **default** guard class of the op — the
/// class the runtime seam produces for the op's commonest form. The three
/// mode-dependent ops carry [`PolicyClass::ModeDependent`] on their row
/// and their per-form classes in [`MODE_DEPENDENT_SPLITS`]; for
/// `search_replace` the row reads [`PolicyClass::AnchoredReplace`] (the
/// anchored-replace class: mandatory default, opt-out available).
#[must_use]
pub fn edit_op_class(tag: &str) -> Option<PolicyClass> {
    EDIT_OP_POLICY
        .iter()
        .find(|row| row.surface == tag)
        .map(|row| row.class)
}

/// One form of a mode-dependent `edit` operation: the payload shape, a
/// human label, and the runtime class that form produces.
///
/// The row itself stays [`PolicyClass::ModeDependent`] — the split is
/// data, so the guard can drive the runtime comparison from the matrix
/// instead of a hardcoded literal list: both forms are
/// asserted against their declared classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeSplit {
    /// The op's wire tag.
    pub tag: &'static str,
    /// A label naming the form (for drift messages).
    pub form: &'static str,
    /// The runtime class this form produces.
    pub class: PolicyClass,
}

/// The mode-dependent op splits, as data: `codeblock_add` / `details_add`
/// are relaxed in append mode (no `index`) and mandatory when
/// index-addressed; `line_insert` is relaxed when anchored and mandatory
/// when addressed by line number.
pub const MODE_DEPENDENT_SPLITS: &[ModeSplit] = &[
    ModeSplit {
        tag: "codeblock_add",
        form: "append mode (no index)",
        class: PolicyClass::OptionalHonoured,
    },
    ModeSplit {
        tag: "codeblock_add",
        form: "index-addressed",
        class: PolicyClass::Mandatory,
    },
    ModeSplit {
        tag: "details_add",
        form: "append mode (no index)",
        class: PolicyClass::OptionalHonoured,
    },
    ModeSplit {
        tag: "details_add",
        form: "index-addressed",
        class: PolicyClass::Mandatory,
    },
    ModeSplit {
        tag: "line_insert",
        form: "anchored",
        class: PolicyClass::OptionalHonoured,
    },
    ModeSplit {
        tag: "line_insert",
        form: "line-number",
        class: PolicyClass::Mandatory,
    },
];

/// A CLI porcelain leaf whose runtime class is the class of the element
/// op it desugars to — the class binding for porcelain leaves, without
/// a requiredness comparison (which cannot work:
/// see [`PolicyClass::exposes_expect_version`]).
///
/// The guard asserts the linked pair carries the same class, so a
/// `Mandatory` ↔ `OptionalHonoured` mix-up on these routes fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliOpLink {
    /// The CLI leaf path (slash-joined).
    pub cli: &'static str,
    /// The `edit` op tag the leaf desugars to.
    pub op: &'static str,
}

/// The porcelain → op links for the CLI rows whose class is not covered
/// by a `PARITY` pair or an MCP surface row.
///
/// The append/insert family travels through the porcelain verbs and
/// links to its op rows (e.g. `nask doc callout add` ⇄ `callout_add`);
/// the mode-dependent adds
/// (`doc codeblock add`, `doc details add`, `doc line insert`) link to
/// their op rows. The mode-dependent CLI links carry the op row's
/// `ModeDependent` class as their surface class (their forms are covered
/// by [`MODE_DEPENDENT_SPLITS`] on the op rows).
///
/// The comment-add porcelain leaves (`doc/comment/add`,
/// `issue/comment/add`) are deliberately NOT linked: the comment-write
/// ops left the `edit` wire (comment content is written through the
/// `comments` tool alone), so there is no op row to bind — the leaf
/// rows' class stands as the mutability data and `check_wiring` still
/// cross-checks it against the exposed `--expect-version` field.
///
/// Leaves whose class has an independent signal — `doc/rename` (a
/// mandatory lifecycle op whose MCP pair [`MCP_POLICY`] row is
/// `Mandatory`; the link here is the pair check), the `PARITY`-mapped
/// leaves, and the read-only/mandatory families whose clap requiredness
/// already agrees — are deliberately NOT linked: a link would duplicate
/// an existing binding, and requiredness (argv) is never used as the
/// class discriminator on either transport.
pub const CLI_OP_LINKS: &[CliOpLink] = &[
    CliOpLink {
        cli: "doc/callout/add",
        op: "callout_add",
    },
    CliOpLink {
        cli: "doc/item/add",
        op: "item_add",
    },
    CliOpLink {
        cli: "doc/link/add",
        op: "link_add",
    },
    CliOpLink {
        cli: "doc/related/add",
        op: "related_add",
    },
    CliOpLink {
        cli: "doc/section/add",
        op: "section_add",
    },
    CliOpLink {
        cli: "doc/table/insert-row",
        op: "table_insert_row",
    },
    CliOpLink {
        cli: "doc/wikilink/add",
        op: "wikilink_add",
    },
    CliOpLink {
        cli: "issue/related/add",
        op: "related_add",
    },
    CliOpLink {
        cli: "issue/related/remove",
        op: "related_remove",
    },
    // The mode-dependent porcelain adds: their surface class is the op
    // row's `ModeDependent` (the forms live in MODE_DEPENDENT_SPLITS).
    CliOpLink {
        cli: "doc/codeblock/add",
        op: "codeblock_add",
    },
    CliOpLink {
        cli: "doc/details/add",
        op: "details_add",
    },
    CliOpLink {
        cli: "doc/line/insert",
        op: "line_insert",
    },
    // The mandatory porcelain set/remove family: linked where the op row
    // agrees, so a row flip on either side fails.
    CliOpLink {
        cli: "doc/frontmatter/remove",
        op: "frontmatter_remove",
    },
    CliOpLink {
        cli: "doc/frontmatter/set",
        op: "frontmatter_set",
    },
    CliOpLink {
        cli: "doc/frontmatter/set-json",
        op: "frontmatter_set_json",
    },
    CliOpLink {
        cli: "doc/category/set",
        op: "category_set",
    },
    CliOpLink {
        cli: "doc/link/edit",
        op: "link_edit",
    },
    CliOpLink {
        cli: "doc/link/remove",
        op: "link_remove",
    },
    CliOpLink {
        cli: "doc/wikilink/edit",
        op: "wikilink_edit",
    },
    CliOpLink {
        cli: "doc/wikilink/remove",
        op: "wikilink_remove",
    },
    CliOpLink {
        cli: "doc/section/move",
        op: "section_move",
    },
    CliOpLink {
        cli: "doc/section/delete",
        op: "section_delete",
    },
    CliOpLink {
        cli: "doc/table/insert-column",
        op: "table_insert_column",
    },
    CliOpLink {
        cli: "doc/codeblock/edit",
        op: "codeblock_edit",
    },
    CliOpLink {
        cli: "doc/codeblock/remove",
        op: "codeblock_remove",
    },
    CliOpLink {
        cli: "doc/details/edit",
        op: "details_edit",
    },
    CliOpLink {
        cli: "doc/details/remove",
        op: "details_remove",
    },
    CliOpLink {
        cli: "doc/related/remove",
        op: "related_remove",
    },
    CliOpLink {
        cli: "doc/supersedes/add",
        op: "supersedes_add",
    },
    CliOpLink {
        cli: "doc/supersedes/remove",
        op: "supersedes_remove",
    },
    CliOpLink {
        cli: "issue/supersedes/add",
        op: "supersedes_add",
    },
    CliOpLink {
        cli: "issue/supersedes/remove",
        op: "supersedes_remove",
    },
    CliOpLink {
        cli: "issue/deps/add",
        op: "deps_add",
    },
    CliOpLink {
        cli: "issue/deps/remove",
        op: "deps_remove",
    },
    CliOpLink {
        cli: "doc/line/replace",
        op: "line_replace",
    },
    CliOpLink {
        cli: "doc/line/remove",
        op: "line_remove",
    },
];

/// Check one op row's class against the op's live runtime classification.
///
/// This is the row-binding primitive: `row_class` is the
/// class the matrix row carries (`ModeDependent` rows are checked through
/// [`check_mode_split`] per form) and `runtime_class` the class the live
/// seam produces — so a falsified row fails with a
/// [`PolicyDriftKind::WiringMismatch`] naming both classes.
#[must_use]
pub fn check_row_class(
    surface: &str,
    row_class: PolicyClass,
    runtime_class: PolicyClass,
) -> Vec<PolicyDrift> {
    if row_class == runtime_class {
        Vec::new()
    } else {
        vec![PolicyDrift {
            surface: surface.to_string(),
            kind: PolicyDriftKind::WiringMismatch,
            detail: format!(
                "the runtime class is {runtime_class:?} but the matrix row says {row_class:?}"
            ),
        }]
    }
}

/// Check one mode-dependent form against the class its
/// [`ModeSplit`] declares.
#[must_use]
pub fn check_mode_split(split: &ModeSplit, runtime_class: PolicyClass) -> Vec<PolicyDrift> {
    check_row_class(
        &format!("{} [{}]", split.tag, split.form),
        split.class,
        runtime_class,
    )
}

/// Check one porcelain CLI leaf against the op row it desugars to: the
/// link is the class binding (the CLI row's class must equal the op row's
/// class, since the porcelain routes through the same seam).
#[must_use]
pub fn check_cli_link(
    link: &CliOpLink,
    cli_class: PolicyClass,
    op_class: PolicyClass,
) -> Vec<PolicyDrift> {
    if cli_class == op_class {
        Vec::new()
    } else {
        vec![PolicyDrift {
            surface: link.cli.to_string(),
            kind: PolicyDriftKind::WiringMismatch,
            detail: format!(
                "the porcelain leaf {cli_class:?} must equal its op row {} {op_class:?}",
                link.op
            ),
        }]
    }
}

/// A drift finding: one partition or wiring violation the guard reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDrift {
    /// The surface the finding is about.
    pub surface: String,
    /// What kind of violation was found.
    pub kind: PolicyDriftKind,
    /// The human-readable detail.
    pub detail: String,
}

/// The class of a reported policy drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyDriftKind {
    /// A live surface has no matrix row (the missing-row probe).
    MissingRow,
    /// A matrix row has no live surface (a stale or renamed row).
    StaleRow,
    /// The row's class does not match the surface's actual wiring.
    WiringMismatch,
    /// Two rows that must agree (a `PARITY` pair) disagree.
    PairMismatch,
    /// A table carries a duplicated surface name.
    DuplicateRow,
}

impl PolicyDrift {
    /// Render the finding as one actionable line.
    #[must_use]
    pub fn render(&self) -> String {
        format!("{:?} [{}]: {}", self.kind, self.surface, self.detail)
    }
}

/// Name-set partition check: every live surface name must appear in
/// `rows` exactly once, and no row may lack a live surface.
///
/// This is the mechanical core of the completeness guard, factored
/// out so the deliberate-missing-row probe can drive it directly: a
/// `live` name absent from `rows` yields [`PolicyDriftKind::MissingRow`].
#[must_use]
pub fn check_partition(
    surface: PolicySurface,
    rows: &[PolicyRow],
    live: &[String],
) -> Vec<PolicyDrift> {
    let mut drifts = Vec::new();

    let mut seen = std::collections::BTreeSet::new();
    for row in rows {
        if !seen.insert(row.surface) {
            drifts.push(PolicyDrift {
                surface: row.surface.to_string(),
                kind: PolicyDriftKind::DuplicateRow,
                detail: format!("duplicate {surface:?} policy row"),
            });
        }
    }

    let row_names: std::collections::BTreeSet<&str> = rows.iter().map(|row| row.surface).collect();
    let live_names: std::collections::BTreeSet<&str> = live.iter().map(String::as_str).collect();

    for name in &live_names {
        if !row_names.contains(*name) {
            drifts.push(PolicyDrift {
                surface: (*name).to_string(),
                kind: PolicyDriftKind::MissingRow,
                detail: format!(
                    "live {surface:?} surface has no policy row — add its guard class to the matrix"
                ),
            });
        }
    }
    for name in &row_names {
        if !live_names.contains(*name) {
            drifts.push(PolicyDrift {
                surface: (*name).to_string(),
                kind: PolicyDriftKind::StaleRow,
                detail: format!(
                    "{surface:?} policy row has no live surface (renamed or removed) — update the matrix"
                ),
            });
        }
    }
    drifts
}

/// The wiring facts of one live surface, as the guard observes them at
/// runtime: how the surface is actually exposed on its transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceWiring {
    /// Whether the surface exposes the expect-version guard field.
    pub exposes_expect_version: bool,
    /// Whether the surface exposes the `search_replace` anchor-only
    /// opt-out field.
    pub exposes_anchor_only: bool,
    /// Whether the surface mutates, where the transport carries its own
    /// signal (the MCP registry's `read_only_hint`); `None` on the CLI
    /// side, where the matrix row is the mutability data.
    pub mutates: Option<bool>,
}

/// Check one row against its live wiring: the class predicates must match
/// the observed exposure, and — where the transport reports it — the
/// mutability flag must agree on both sides.
#[must_use]
pub fn check_wiring(surface: &str, class: PolicyClass, wiring: SurfaceWiring) -> Vec<PolicyDrift> {
    let mut drifts = Vec::new();
    if let Some(mutates) = wiring.mutates
        && class.mutates() != mutates
    {
        drifts.push(PolicyDrift {
            surface: surface.to_string(),
            kind: PolicyDriftKind::WiringMismatch,
            detail: format!(
                "row says mutates={} but the surface reports mutates={mutates}",
                class.mutates()
            ),
        });
    }
    if class.exposes_expect_version() != wiring.exposes_expect_version {
        drifts.push(PolicyDrift {
            surface: surface.to_string(),
            kind: PolicyDriftKind::WiringMismatch,
            detail: format!(
                "token-field exposure is {} but the class {} it",
                wiring.exposes_expect_version,
                if class.exposes_expect_version() {
                    "requires"
                } else {
                    "forbids"
                }
            ),
        });
    }
    if class.exposes_anchor_opt_out() != wiring.exposes_anchor_only {
        drifts.push(PolicyDrift {
            surface: surface.to_string(),
            kind: PolicyDriftKind::WiringMismatch,
            detail: format!(
                "anchor-only exposure is {} but the class {} it",
                wiring.exposes_anchor_only,
                if class.exposes_anchor_opt_out() {
                    "requires"
                } else {
                    "forbids"
                }
            ),
        });
    }
    drifts
}

#[cfg(test)]
mod tests {
    //! The guard's own RED/GREEN probes: the partition check must fail on
    //! a deliberately missing row before the live walk can pass.
    #![expect(
        clippy::expect_used,
        reason = "the probes expect declared rows to exist"
    )]

    use super::{
        CLI_OP_LINKS, CLI_POLICY, EDIT_OP_POLICY, Exemption, MCP_POLICY, MODE_DEPENDENT_SPLITS,
        PolicyClass, PolicyDriftKind, PolicySurface, SurfaceWiring, check_cli_link,
        check_mode_split, check_partition, check_row_class, check_wiring, edit_op_class,
    };

    /// The deliberately-missing-row probe (the guard's RED contract):
    /// a live surface name that has no row must produce
    /// exactly one `MissingRow` drift, so a new mutating tool/path can
    /// never pass the guard silently.
    #[test]
    fn a_live_surface_without_a_row_is_a_missing_row_drift() {
        let rows = [
            super::row("read", PolicyClass::ReadOnly),
            super::row("edit", PolicyClass::UnifiedEdit),
            super::row("delete", PolicyClass::Mandatory),
        ];
        let live = vec![
            "read".to_string(),
            "edit".to_string(),
            "delete".to_string(),
            "brand_new_mutator".to_string(),
        ];
        let drifts = check_partition(PolicySurface::Mcp, &rows, &live);
        assert_eq!(
            drifts.len(),
            1,
            "exactly the missing row drifts: {drifts:?}"
        );
        assert_eq!(drifts[0].surface, "brand_new_mutator");
        assert_eq!(drifts[0].kind, PolicyDriftKind::MissingRow);
    }

    /// The inverse probe: a stale row (no live surface) must drift too,
    /// so a rename cannot leave a dead row behind.
    #[test]
    fn a_row_without_a_live_surface_is_a_stale_row_drift() {
        let rows = [
            super::row("read", PolicyClass::ReadOnly),
            super::row("old_name", PolicyClass::Mandatory),
        ];
        let live = vec!["read".to_string()];
        let drifts = check_partition(PolicySurface::Mcp, &rows, &live);
        assert_eq!(drifts.len(), 1, "exactly the stale row drifts: {drifts:?}");
        assert_eq!(drifts[0].surface, "old_name");
        assert_eq!(drifts[0].kind, PolicyDriftKind::StaleRow);
    }

    /// A duplicated row is a drift (the name-set equality would otherwise
    /// mask a row edit).
    #[test]
    fn a_duplicate_row_is_a_drift() {
        let rows = [
            super::row("read", PolicyClass::ReadOnly),
            super::row("read", PolicyClass::Mandatory),
        ];
        let live = vec!["read".to_string()];
        let drifts = check_partition(PolicySurface::Mcp, &rows, &live);
        assert!(
            drifts
                .iter()
                .any(|drift| drift.kind == PolicyDriftKind::DuplicateRow),
            "a duplicate row drifts: {drifts:?}"
        );
    }

    /// The wiring probe: a mutating surface reported by the registry can
    /// never hide under a read-only row; the exposure predicates fail in
    /// both directions.
    #[test]
    fn wiring_mismatches_fail_in_both_directions() {
        let read_only_wiring = SurfaceWiring {
            exposes_expect_version: false,
            exposes_anchor_only: false,
            mutates: Some(false),
        };
        assert!(
            check_wiring("read", PolicyClass::ReadOnly, read_only_wiring).is_empty(),
            "a read-only surface matches its row"
        );
        let exempt_wiring = SurfaceWiring {
            exposes_expect_version: false,
            exposes_anchor_only: false,
            mutates: Some(true),
        };
        assert!(
            check_wiring(
                "doc_create",
                PolicyClass::Exempt(Exemption::Create),
                exempt_wiring
            )
            .is_empty(),
            "an exempt create without the token field matches its row"
        );
        let drifts = check_wiring("doc_create", PolicyClass::ReadOnly, exempt_wiring);
        assert!(
            drifts
                .iter()
                .any(|drift| drift.kind == PolicyDriftKind::WiringMismatch
                    && drift.detail.contains("mutates")),
            "a mutating surface can never hide under a ReadOnly row: {drifts:?}"
        );

        let opt_out_wiring = SurfaceWiring {
            exposes_expect_version: true,
            exposes_anchor_only: true,
            mutates: Some(true),
        };
        assert!(
            check_wiring("edit", PolicyClass::UnifiedEdit, opt_out_wiring).is_empty(),
            "the unified-edit row carries the opt-out field"
        );
        let drifts = check_wiring("delete", PolicyClass::Mandatory, opt_out_wiring);
        assert!(
            drifts
                .iter()
                .any(|drift| drift.kind == PolicyDriftKind::WiringMismatch
                    && drift.detail.contains("anchor-only")),
            "the anchor-only opt-out is scoped to the unified edit surface: {drifts:?}"
        );
        let cli_wiring = SurfaceWiring {
            exposes_expect_version: true,
            exposes_anchor_only: false,
            mutates: None,
        };
        assert!(
            check_wiring("doc/comment/add", PolicyClass::OptionalHonoured, cli_wiring).is_empty(),
            "the CLI mutability column is the row itself"
        );
    }

    /// The op lookup resolves every tag in its own table (and rejects an
    /// unknown tag) — the op partition's data accessor.
    #[test]
    fn edit_op_class_resolves_the_table_and_rejects_unknown_tags() {
        assert_eq!(
            edit_op_class("comment_add"),
            None,
            "the comment-write pair retired from the edit wire"
        );
        assert_eq!(edit_op_class("comment_update"), None);
        assert_eq!(
            edit_op_class("frontmatter_set"),
            Some(PolicyClass::Mandatory)
        );
        assert_eq!(
            edit_op_class("codeblock_add"),
            Some(PolicyClass::ModeDependent)
        );
        assert_eq!(
            edit_op_class("search_replace"),
            Some(PolicyClass::AnchoredReplace),
            "the anchored-replace op row never reports the surface class"
        );
        assert_eq!(edit_op_class("no_such_op"), None);
        assert!(
            !EDIT_OP_POLICY.is_empty() && MCP_POLICY.len() == 23,
            "the tables stay populated"
        );
        assert_eq!(
            CLI_POLICY
                .iter()
                .filter(|row| row.class == PolicyClass::ReadOnly)
                .count(),
            48,
            "the CLI read-only row count is pinned by review"
        );
    }

    /// The RED probe: a falsified row class must
    /// drift against the live runtime class. The mutation lives on the
    /// ROW argument side of this call, exactly as a falsified table row
    /// would reach the guard.
    #[test]
    fn a_falsified_row_class_drifts_against_the_runtime_class() {
        // The live `link_add` runtime class is OptionalHonoured; a row
        // claiming Mandatory must be reported.
        let drifts = check_row_class(
            "link_add",
            PolicyClass::Mandatory,
            PolicyClass::OptionalHonoured,
        );
        assert_eq!(drifts.len(), 1, "the falsified row drifts: {drifts:?}");
        assert_eq!(drifts[0].kind, PolicyDriftKind::WiringMismatch);
        assert_eq!(drifts[0].surface, "link_add");
        assert!(
            drifts[0]
                .detail
                .contains("runtime class is OptionalHonoured"),
            "the drift names both classes: {}",
            drifts[0].detail
        );
        // The true row does not drift.
        assert!(
            check_row_class(
                "link_add",
                PolicyClass::OptionalHonoured,
                PolicyClass::OptionalHonoured
            )
            .is_empty(),
            "the true row matches its runtime class"
        );
    }

    /// A falsified mode-dependent split drifts per form.
    #[test]
    fn a_falsified_mode_split_drifts_per_form() {
        let relaxed = MODE_DEPENDENT_SPLITS
            .iter()
            .find(|split| split.tag == "codeblock_add" && split.form.contains("append"))
            .expect("the append form is declared");
        assert!(
            check_mode_split(relaxed, PolicyClass::OptionalHonoured).is_empty(),
            "the append form matches its declared relaxed class"
        );
        let drifts = check_mode_split(relaxed, PolicyClass::Mandatory);
        assert_eq!(drifts.len(), 1, "the falsified form drifts: {drifts:?}");
        assert!(
            drifts[0].surface.contains("codeblock_add"),
            "the drift names the tag and form: {}",
            drifts[0].surface
        );
    }

    /// The class-binding probe: a porcelain leaf whose class disagrees
    /// with its op row drifts.
    #[test]
    fn a_cli_link_class_disagreement_drifts() {
        let link = CLI_OP_LINKS
            .iter()
            .find(|link| link.cli == "doc/callout/add")
            .expect("the link is declared");
        assert!(
            check_cli_link(
                link,
                PolicyClass::OptionalHonoured,
                PolicyClass::OptionalHonoured
            )
            .is_empty(),
            "the linked pair agrees"
        );
        let drifts = check_cli_link(link, PolicyClass::Mandatory, PolicyClass::OptionalHonoured);
        assert_eq!(drifts.len(), 1, "the disagreement drifts: {drifts:?}");
        assert_eq!(drifts[0].surface, "doc/callout/add");
        assert!(
            drifts[0].detail.contains("callout_add"),
            "the drift names the op row: {}",
            drifts[0].detail
        );
    }
}
