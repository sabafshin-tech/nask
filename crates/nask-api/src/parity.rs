// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! The 1:1 CLI↔MCP surface mapping tables.
//!
//! Pure data, no dependencies: both frontends read these tables at build/
//! runtime for gating and the parity tests walk them against the live
//! surfaces (clap tree and rmcp tool router). Drift in either direction
//! fails `mcp_test.rs` (registry-walk parity) — see the table docs.

/// The 1:1 CLI-command ↔ MCP-tool mapping, as `(cli path, tool name)`.
///
/// This table is the single source of truth for parity: the test suite
/// asserts that the mapped CLI leaves plus [`CLI_ONLY`] equal the clap
/// tree, and that the mapped tools plus [`MCP_ONLY`] equal
/// `tool_router().list_all()`.
///
/// Tool names are permanent: renaming a tool breaks clients with stale
/// cached tool lists (`listChanged` is not enough — see the Linear
/// `save_issue` precedent). Any future consolidation must land here
/// before first push, never after.
pub const PARITY: &[(&[&str], &str)] = &[
    // `vault info` is the CLI face of the read-only `vault_info` tool;
    // `nask init` is a local-admin operation (CLI_ONLY).
    (&["vault", "info"], "vault_info"),
    // The explicit operator index rebuild (`nask vault index rebuild`)
    // ↔ the `reindex` tool.
    (&["vault", "index", "rebuild"], "reindex"),
    // The unified read/edit surface: the top-level `nask read`/`nask
    // edit` commands map 1:1 to the `read`/`edit` tools.
    (&["read"], "read"),
    (&["edit"], "edit"),
    // The unified soft-delete/restore surface. `nask delete <target>
    // --version <v>` maps 1:1 to the `delete` tool and `nask restore
    // <target>` to `restore`; the `doc delete` / `issue delete` porcelain
    // verbs stay (CLI_ONLY below), routing through the same core seam.
    (&["delete"], "delete"),
    (&["restore"], "restore"),
    (&["doc", "create"], "doc_create"),
    // The doc-read family folds into the `read` tool's `view` enum; the
    // CLI porcelain verbs stay (CLI_ONLY below).
    (&["doc", "import"], "doc_import"),
    (&["doc", "rename"], "doc_rename"),
    // `doc query` / `issue query` fold into the `search` tool's `scope`
    // param (docs/issues); the CLI query verbs stay (CLI_ONLY below).
    (&["issue", "create"], "issue_create"),
    // The operator archive verb (`nask issue archive` ↔ the
    // `issue_archive` tool) compacts already-closed issue markdown files
    // into the JSONL closed archive.
    (&["issue", "archive"], "issue_archive"),
    /* The archive hydrate verb (`nask vault archive hydrate` ↔ the
    `archive_hydrate` tool) materializes archived records back to
    markdown from the parsed record. The read-only siblings
    (`list`/`inspect`/`verify`) stay CLI-only below — their MCP faces
    are the archive-aware `list` and `read` surfaces, and `verify` is a
    report over the local logs. */
    (&["vault", "archive", "hydrate"], "archive_hydrate"),
    (&["search"], "search"),
    (&["issue", "update"], "issue_update"),
    // The aggregate validity gate.
    (&["vault", "validate"], "validate"),
    // The doctor repair catalogue's CLI face; the tool is coupled to
    // the `doctor fix` verb.
    (&["vault", "doctor", "fix"], "doctor_fix"),
    // The fix-based formatter leaf pairs with the `vault_fmt` tool — an
    // explicit per-action tool whose `check` argument defaults to true
    // (a write is an explicit opt-in), while the CLI keeps
    // write-by-default with `--check` as the preview; the `--diff`
    // rendering stays a CLI presentation.
    (&["vault", "fmt"], "vault_fmt"),
    /* The config surface. The read tool's canonical CLI face is
    `config list`; `get`/`effective`/`where`/`check` are its documented
    CLI_ONLY folds (one read tool with an action enum on the wire). The
    mutation tool's face is `config set`; `config unset` is gated by the
    same tool name via the CLI_ONLY synthetic mapping below. */
    (&["config", "list"], "config"),
    (&["config", "set"], "config_set"),
    // The ONE generic resource-lookup tool — the CLI command renders the
    // actual served resource body (the `schema` command's --print is the
    // nask.yaml CONFIG schema, a different document).
    (&["resource", "get"], "resource_get"),
];

/// CLI leaves deliberately without an MCP tool (documented exclusions).
pub const CLI_ONLY: &[&[&str]] = &[
    // `nask init` creates the vault; its read-only counterpart is the
    // `vault_info` tool, whose CLI face is `nask vault info`.
    &["init"],
    // `nask vault lint` adds exit codes (0/1/2) and file paths for the
    // terminal; its MCP face is the `validate` tool, which returns the
    // same lint findings + block validation in `findings`.
    &["vault", "lint"],
    // `doc read` is the doc-scoped CLI alias of the unified `read` tool:
    // the tool resolves doc targets exactly as the top-level `nask read`
    // does, so there is one `read` tool for both CLI leaves.
    &["doc", "read"],
    // `issue read` is the issue-scoped CLI alias of the unified `read`
    // tool — the same resolution path as `nask read <issue-id>`.
    &["issue", "read"],
    /* `issue links` is the CLI porcelain for the `read` tool's
    `commits` view — the commits whose messages reference an issue,
    resolved from the repository history. The human-facing verb stays a
    CLI-only leaf over the same resolver, cache, and truncation flag;
    the wire face is `read` with `view: commits` (the same fold shape as
    `vault overview` → `read` `view: overview`). */
    &["issue", "links"],
    /* `vault overview` is the CLI face of the `read` tool's `overview`
    view — the deterministic whole-vault summary, exposed through the
    `read` tool's view enum exactly like `doc read` and `issue read`
    (no dedicated tool; the dedicated `nask vault overview` command is
    the human-facing leaf and the `read` tool serves the same report
    over the wire with `view:overview`). */
    &["vault", "overview"],
    // `vault index status` is a CLI-only rendering leaf over the same
    // derived-index state the `vault_info` tool reports (the canonical
    // op named in the exclusion reason).
    &["vault", "index", "status"],
    // Soft-delete is local filesystem hygiene; the MCP faces are the
    // unified `delete`/`restore` tools.
    &["doc", "delete"],
    // Removing an in-place register entry is repository hygiene over the
    // vault's own configuration: it takes no document position in the
    // graph, so it has no wire face while the per-action surface lasts.
    &["doc", "unmanage"],
    // Repairing inbound links after a user-made move is an explicit,
    // token-free bulk rewrite with per-file CAS — the same class as the
    // other CLI-only host-side repair and formatting leaves.
    &["doc", "repair-links"],
    // External-editor editing is an interactive terminal operation.
    &["doc", "edit"],
    /* The diagnose parent `vault doctor` is NOT a parity leaf: it is a
    parent command (its `fix` subcommand is the exact MCP pair above).
    The CLI_ONLY synthetic mapping in `nask` still gates the bare
    diagnose invocation by the `doctor` name. */
    /* The read-only archive reports: `list` and `inspect` are human
    renderings of state the archive-aware MCP `list` tool and the
    `read` tool's archived-id resolution already serve; `verify` is a
    report over the local JSONL logs (report-only; repair stays
    manual). The mutating verb (`hydrate`) is the PARITY row above. */
    &["vault", "archive", "list"],
    &["vault", "archive", "inspect"],
    &["vault", "archive", "verify"],
    // `vault resources list` is the CLI-only porcelain over the listing
    // assembly the protocol's `resources/list` channel serves; the read
    // leaf (`resource get` → `resource_get`) is the PARITY row above.
    &["vault", "resources", "list"],
    // The server itself.
    &["mcp"],
    // Shell completion scripts are generated, not a knowledge-base tool.
    &["completion"],
    /* The config read family folds into the `config` tool's action enum
    (list/get/effective/where/check) — the human porcelain verbs stay
    CLI-only leaves over the same core readers. `config unset` folds
    into `config_set` (the mutation tool's unset op); `config schema`
    is host-side editor tooling and `config edit` is the interactive
    escape hatch — both CLI-only by the `completion` precedent. */
    &["config", "get"],
    &["config", "effective"],
    &["config", "where"],
    &["config", "check"],
    &["config", "unset"],
    &["config", "schema"],
    &["config", "edit"],
    // Issue read is a rendering concern; issue_update stays the MCP
    // mutation surface.
    &["issue", "show"],
    // Soft-delete is local filesystem hygiene; the MCP faces are the
    // unified `delete`/`restore` tools.
    &["issue", "delete"],
    // External-editor editing is an interactive terminal operation.
    &["issue", "edit"],
    // Frontmatter-family mutations fold into the unified `edit` tool on
    // the MCP side; these human porcelain verbs route through the same
    // core seam internally (their grammars stay byte-stable), so they
    // remain CLI-only leaves.
    &["doc", "frontmatter", "set"],
    &["doc", "frontmatter", "set-json"],
    &["doc", "frontmatter", "remove"],
    &["doc", "category", "set"],
    // Link-family mutations fold the same way — porcelain verbs
    // preserved over the shared element-op seam.
    &["doc", "link", "add"],
    &["doc", "link", "edit"],
    &["doc", "link", "remove"],
    &["doc", "wikilink", "add"],
    &["doc", "wikilink", "edit"],
    &["doc", "wikilink", "remove"],
    // Block-elements mutations fold the same way — porcelain verbs
    // preserved over the shared element-op seam.
    &["doc", "section", "add"],
    &["doc", "section", "move"],
    &["doc", "section", "delete"],
    &["doc", "table", "insert-row"],
    &["doc", "table", "insert-column"],
    &["doc", "item", "add"],
    &["doc", "callout", "add"],
    &["doc", "codeblock", "add"],
    &["doc", "codeblock", "edit"],
    &["doc", "codeblock", "remove"],
    &["doc", "details", "add"],
    &["doc", "details", "edit"],
    &["doc", "details", "remove"],
    // The relationships family folds the same way — porcelain verbs
    // preserved over the shared element-op seam (doc and issue sides;
    // the issue pipeline answers issue targets). The dependency pair
    // (`issue deps`) is issue-to-issue and folds into the same seam.
    &["doc", "related", "add"],
    &["doc", "related", "remove"],
    &["doc", "supersedes", "add"],
    &["doc", "supersedes", "remove"],
    &["doc", "comment", "add"],
    &["issue", "related", "add"],
    &["issue", "related", "remove"],
    &["issue", "supersedes", "add"],
    &["issue", "supersedes", "remove"],
    &["issue", "deps", "add"],
    &["issue", "deps", "remove"],
    &["issue", "comment", "add"],
    // The comment porcelain (`comment list` and `comment show`) folds
    // into the ONE `comments` tool on the MCP side (`op: list|show`);
    // the leaves stay CLI-only porcelain over the same core seam (the
    // parity walk asserts CLI-tree equality).
    &["doc", "comment", "show"],
    &["issue", "comment", "show"],
    &["doc", "comment", "list"],
    &["issue", "comment", "list"],
    // Line-surgery mutations fold into the unified `edit` tool as element
    // ops (routing through the same unified line seam in core); the human
    // porcelain verbs stay CLI-only leaves.
    &["doc", "line", "insert"],
    &["doc", "line", "replace"],
    &["doc", "line", "remove"],
    /* The query verbs fold into the `search` tool's `scope` param on
    the MCP side (docs/issues); the CLI keeps its scoped porcelain
    verbs over the same core DSL seam (same grammar, same engine). The
    parse/explain output is the `--explain` flag on `nask search` /
    `nask doc query` / `nask issue query`. */
    &["doc", "query"],
    &["issue", "query"],
    /* The element LIST reads: the seven kind leaves (a doc's
    codeblock/details/link/wikilink/related and an issue's
    related/subtask) fold into the ONE `elements(target, view,
    section?)` tool on the MCP side, its `view` value the route
    discriminator; the supersede pair and `issue deps list` name
    `read view=meta` as their canonical op (the edge frontmatter
    inventory). The comment list leaves sit with the comment porcelain
    above; every leaf here stays a CLI-only porcelain verb over the
    same core scanners (`nask doc codeblock list`, `nask issue subtask
    list`, and their siblings). */
    &["doc", "codeblock", "list"],
    &["doc", "details", "list"],
    &["doc", "link", "list"],
    &["doc", "wikilink", "list"],
    &["doc", "related", "list"],
    &["doc", "supersedes", "list"],
    &["issue", "related", "list"],
    &["issue", "supersedes", "list"],
    &["issue", "deps", "list"],
    &["issue", "subtask", "list"],
    /* The doc-read family folds into the unified `read` tool's `view`
    enum on the MCP side (category and frontmatter get/list land in
    `view=meta`) — the human porcelain verbs stay CLI-only leaves over
    the same core readers (`nask doc show`, `nask doc toc`, and their
    siblings). */
    &["doc", "show"],
    &["doc", "toc"],
    &["doc", "links"],
    &["doc", "section", "read"],
    &["doc", "table", "rows"],
    &["doc", "category", "get"],
    &["doc", "frontmatter", "get"],
    &["doc", "frontmatter", "list"],
    /* The entity listings fold into the ONE `list(kind: doc|issue)`
    tool on the MCP side (kind is the route discriminator) and the
    subtask toggle is the `subtask` op of `issue_update` — the human
    porcelain verbs stay CLI-only leaves over the same core
    filter/sort/pagination seam (`nask doc list`, `nask issue list`,
    `nask issue subtask set`). The derived ready listing is the same
    fold shape: `nask issue ready` is the CLI face of the wire's
    `kind: ready` arm — same predicate, same semantics, each side
    covered by its own behavioural test. */
    &["doc", "list"],
    &["issue", "list"],
    &["issue", "ready"],
    &["issue", "subtask", "set"],
];

/// MCP tools without a CLI leaf (protocol-level conveniences).
///
/// `elements`: its MCP-side ONE tool is the names-only fold of seven
/// CLI-side porcelain leaves (all `CLI_ONLY` above) — a doc's
/// `codeblock list`, `details list`, `link list`, `wikilink list`, and
/// `related list`; an issue's `related list` and `subtask list` — so
/// there is no single CLI leaf to map it to. The fold is names-only:
/// the CLI keeps its per-view verb grammar over the same core scanners,
/// and no argument parity is claimed. `list` is the same shape: its
/// MCP-side ONE tool covers the CLI-side `doc list` / `issue list` /
/// `issue ready` porcelain leaves (folded above into `CLI_ONLY`),
/// kind-discriminated on the wire. The wire window is wider than either
/// listing CLI face by design: `offset` (all kinds) and the doc kind's
/// `limit` are wire-only, and the wire's `limit` defaults to 20 where
/// the CLI issue face's `--limit` defaults to all. The wire's
/// `kind: ready` arm is the derived ready listing — the same predicate
/// and semantics as the CLI `nask issue ready` leaf, each side covered
/// by its own behavioural test.
///
/// `comments` is the same fold shape over the CLI comment porcelain
/// (`doc comment list|show|add`, `issue comment list|show|add`, all
/// `CLI_ONLY` above): ONE comment-centric tool for docs and issues,
/// op-discriminated on the wire (`list`/`show`/`add`/`update`). The
/// `update` op is wire-only — the CLI comment porcelain stays
/// list/show/add over the same core seam.
pub const MCP_ONLY: &[&str] = &["comments", "list", "elements"];
