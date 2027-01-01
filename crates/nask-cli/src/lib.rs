// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! nask library surface: the clap command tree.
//!
//! The binary (`main.rs`) owns the implementations; this module exists so
//! the MCP server's parity tests can walk the real command tree via
//! [`command_tree`] instead of a hand-maintained list.

use clap::builder::PossibleValuesParser;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use nask_core::codeblock::CODEBLOCK_LANGS;
use nask_core::issue::Priority;
use nask_core::workflow::InitWorkflow;
use std::path::PathBuf;

/// Success exit code.
pub const EXIT_SUCCESS: i32 = 0;

/// Clean defined negative exit code: no matches, findings, pending
/// changes, or no links.
pub const EXIT_NEGATIVE: i32 = 1;

/// Every error class exit code: usage, validation, stale-version
/// rejection, and any command error.
pub const EXIT_ERROR: i32 = 2;

/// The `nask init --workflow` choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum WorkflowChoice {
    /// Simple statuses (`open/in_progress/blocked/deferred/closed`) with
    /// free movement between them and a close from `in_progress` — the
    /// default (the compiled-in workflow; no config keys are written
    /// unless `--write-full` pins them).
    #[default]
    Simple,
    /// The full review-as-state FSM (`review`/`fix`/`re_review`/
    /// `integrate` states), written as explicit `status_*` keys.
    Fsm,
}

impl From<WorkflowChoice> for InitWorkflow {
    fn from(choice: WorkflowChoice) -> Self {
        match choice {
            WorkflowChoice::Simple => InitWorkflow::Simple,
            WorkflowChoice::Fsm => InitWorkflow::Fsm,
        }
    }
}

/// Nask — a typed Markdown knowledge base for your repo.
///
/// Docs and issues live as plain Markdown in one vault and one graph.
/// Every MCP tool has a CLI counterpart; the CLI additionally carries
/// host-side and porcelain leaves (`nask mcp`). The served guide index is
/// `nask resource get nask://guide`.
///
/// Exit codes (rg-style, documented per command where they differ):
/// `0` success; `1` a check's negative outcome (no matches, findings,
/// pending changes, no links); `2` any error; `141` stdout closed early
/// by a broken pipe. Details: `nask://reference/cli`.
#[derive(Parser)]
#[command(
    name = "nask",
    version,
    arg_required_else_help = true,
    subcommand_required = true,
    propagate_version = true
)]
pub struct Cli {
    /// The subcommand to run.
    #[command(subcommand)]
    pub command: Commands,
}

/// The top-level `nask` subcommand tree (one arm per CLI feature).
#[derive(Subcommand)]
pub enum Commands {
    /// Initialize a Nask vault in the current repository
    ///
    /// Details: `nask://guide/getting-started`
    Init {
        /// Id prefix for generated doc ids (default NASK)
        #[arg(long)]
        prefix: Option<String>,
        /// Issue workflow written into nask.yaml: simple (default —
        /// `open`/`in_progress`/`blocked`/`deferred`/`closed`) or fsm
        /// (the full review-as-state machine, written as explicit keys)
        #[arg(long, value_enum, default_value_t = WorkflowChoice::Simple)]
        workflow: WorkflowChoice,
        /// Write the full default config (all blocks) for discovery/editing.
        /// Without this flag, only `version` + `prefix` (+ the workflow keys
        /// for `--workflow fsm`) are written — the rest is compiled into the
        /// binary. No `.nask/schema.yaml` is written in either case (schema
        /// stays built-in-only).
        #[arg(long)]
        write_full: bool,
    },
    /// Configuration: inspect and change `.nask/nask.yaml` — the one
    /// config surface.
    ///
    /// `list`/`get`/`effective`/`where`/`check` read; `set`/`unset`
    /// write through validate-the-result, a lossless YAML patch, an
    /// atomic write, and a version-token CAS; `schema` prints or installs
    /// the editor JSON Schema; `edit` opens the file in `$EDITOR`.
    /// The MCP counterparts are the `config` (read) and `config_set`
    /// (mutation) tools.
    ///
    /// Details: `nask://config/overview`
    Config {
        /// The config subcommand to run.
        #[command(subcommand)]
        command: ConfigCommands,
    },
    /// Unified numbered read: the numbered lines of any target, with the
    /// current `version:` token for a subsequent `--expect-version` on
    /// `edit` (the cheap token path: `--mode map` — bounded structure,
    /// no body).
    ///
    /// Targets are doc id/stem/path, issue id, archived issue id, or a
    /// plain Markdown path under the vault. Returns 1-based lines in
    /// full-document coordinates with byte-exact text: the terminator
    /// field rides only when it is not LF (absent means `"\n"`), the
    /// deepest `section:` path only when it changes (absent carries the
    /// previous value forward), and the `protected:` flag only when
    /// true. Numbered lines are capped at 2,000 characters per line: a
    /// capped line carries `text_truncated: true` in JSON and a
    /// `[truncated]` marker in human output, while edits still address
    /// the original text. The default read caps at 2,048 lines;
    /// `--range LO HI` and a section slice lift the line cap only, while
    /// the 2,000-character per-line cap remains. `--all` reveals the
    /// hidden managed surface (History/Comments sections and managed
    /// frontmatter fields), each flagged `protected`; `--map-free` omits
    /// the section map from the payload (`full` and `slice` modes);
    /// `--mode markdown` returns the uncapped canonical document text
    /// verbatim on stdout (no `target:` / `version:` trailers) for file
    /// capture; `--mode version` prints the bare token line, so `nask
    /// read <target> --mode version | nask edit <target> --expect-version
    /// -` composes. JSON reports `text_truncated` per capped line,
    /// `truncated` when the line cap applies, `lines_shown` for the
    /// lines served, and full-payload `line_truncations` when nonzero; a
    /// slice payload carries the per-line flag on each capped line and
    /// no aggregate count field. A file over about 1 MiB still reads and
    /// carries a size note on stderr; an empty file or a whitespace-only
    /// file carries its own note. Every version-returning mode (`full`,
    /// `map`, `slice`, `markdown`, `version`, `integrity`) serves the
    /// current version token; `edit` compares it against the target's
    /// current content, and a stale token rejects loudly. `neighbors`
    /// and `path` are traversal views and serve NO version (their
    /// payloads carry the graph shape only). The `meta` view serves docs
    /// and live issues; `section` and `table` serve docs, live and
    /// archived issues, and plain Markdown; `links` serves the graph's
    /// node kinds (doc, live and archived issue); `toc` serves doc
    /// targets only (a non-doc target has no auto-TOC subject). These
    /// are MCP-face views of the `read` tool (this CLI face covers the
    /// file-target modes).
    ///
    /// Details: `nask://reference/read`
    #[command(after_long_help = r#"Examples:
  nask read <target>
  nask read <target> --mode map
  nask read <target> --mode version | nask edit <target> --expect-version -
  nask read <target> --mode slice --section "Related" --all"#)]
    //
    // Stays CLI-local (see params.rs / mcp ReadArgs) — field help texts
    // differ per frontend by design.
    Read {
        /// Target reference: doc id/file stem/documented path, issue
        /// id, archived issue id, or a plain Markdown path under the
        /// vault.
        target: String,
        /// 1-based inclusive line range in full-document coordinates
        /// (e.g. `--range 1 100`); disables the 2,048-line cap only; the
        /// 2,000-character per-line cap remains. `full` and `slice` modes.
        #[arg(long, num_args = 2, value_names = ["LO", "HI"])]
        range: Option<Vec<usize>>,
        /// Include hidden protected lines (managed History/Comments
        /// sections and managed frontmatter fields), each flagged
        /// `protected`. `full` and `slice` modes.
        #[arg(long)]
        all: bool,
        /// Read mode: `full` (the default — the numbered read leading
        /// with the canonical section map), `map` (the section map only
        /// — the CHEAP TOKEN PATH for `--expect-version`: bounded
        /// structure, no body), `slice` (the map plus one targeted
        /// slice addressed by `--section` or `--range`), `markdown`
        /// (the cooked read: the canonical document text — frontmatter
        /// and folds included, no map, line numbers, caps, or markers),
        /// `version` (the bare token fetch: one token line on stdout,
        /// the pipe source for `--expect-version -`), `integrity` (the
        /// document-level link-integrity report), `neighbors` (the
        /// typed N-hop neighborhood, filtered by
        /// `--depth`/`--edge`/`--direction`), or `path` (the shortest
        /// typed path to `--to`).
        #[arg(long, default_value = "full")]
        mode: String,
        /// The hop depth (`1..=3`); `neighbors` mode only. Defaults to 1.
        #[arg(long)]
        depth: Option<usize>,
        /// The edge filter (`all` | `wikilink` | `related` | `supersedes` |
        /// `blocked_by` | `blocks`); `neighbors` and `path` modes only.
        /// Defaults to `all`.
        #[arg(long)]
        edge: Option<String>,
        /// The direction (`both` | `in` | `out`); `neighbors` mode only.
        /// Defaults to `both`.
        #[arg(long)]
        direction: Option<String>,
        /// The other endpoint reference (doc id, issue id, plain path, or
        /// archived id); `path` mode only.
        #[arg(long)]
        to: Option<String>,
        /// Root-anchored `/`-separated heading path of the slice target
        /// (e.g. `--section Design/Details`); the path must match a
        /// section-map entry exactly — unknown or ambiguous paths error
        /// loudly with line context. When no entry matches exactly, a
        /// UNIQUE leaf resolves (the last path segment across all
        /// sections); several candidates reject loudly with each path
        /// and line range. A `/` inside a heading TITLE is spelled with
        /// a doubled slash: a heading `Design/Details` is addressed as
        /// `--section Design//Details` (the MCP face needs no escape —
        /// its section arg is a JSON array of strings).
        /// `slice` mode only.
        #[arg(long)]
        section: Option<String>,
        /// Omit the canonical section map from the payload (the
        /// map-free mode): `full` and `slice` serve an empty `"map"`
        /// instead of the section inventory — a smaller `--json` payload
        /// when only the lines are needed. The `map` mode serves the map
        /// by definition and rejects the flag.
        #[arg(long)]
        map_free: bool,
        /// Emit typed JSON (field names match the MCP `read` tool).
        #[arg(long)]
        json: bool,
    },
    /// Unified versioned edit: apply insert / update / replace / delete
    /// operations to any target, bound to an `expect-version` token.
    ///
    /// Operations address 1-based line ranges (`--range LO HI`) or a
    /// heading path (`--section PATH...`, mutually exclusive), each
    /// carrying a `--kind` (default `update`) and `--content` (`-` for
    /// stdin). The batch must carry the target's current token (any
    /// surface that serves it works; a stale token rejects loudly) —
    /// except the `search_replace` anchor-only opt-out (`--anchor-only`),
    /// where no token means the live unique anchor is the only freshness
    /// carrier and a supplied token is still enforced. Every operation is
    /// classified before anything is written: both outcomes print a
    /// per-op verdict table, and a rejected batch (stale token, overlap,
    /// protected managed range, bad range) exits nonzero with one
    /// structured `{op, kind, ok, reason?, suggestion?}` verdict per
    /// operation — typed JSON through `--json` — while writing zero
    /// bytes. `--dry-run` validates and reports without writing: a
    /// changed batch returns the post-prepare candidate text and the same
    /// delta warnings as apply (under `conformance.writes: block` a newly
    /// introduced finding refuses the simulation as it refuses the write)
    /// under the pre-edit snapshot version. The delegated ops
    /// (`category_set`, the supersedes and deps pairs, the line trio) are
    /// not simulated — each emits one structured `NOT-SIMULATED` warning,
    /// its `elements` report keeps `changed: false` with no details note,
    /// and no `ops` verdict is synthesised; `--kind search_replace`
    /// rejects `--dry-run` with the op-0 rejection envelope carrying the
    /// target's current version. `--json` omits the resulting document
    /// text by default (`text_omitted: true`); pass `--include-text` to
    /// include it. The human rendering always prints the resulting text,
    /// and under `--dry-run` `--include-text` returns the post-prepare
    /// candidate. The MCP counterpart is the `edit` tool.
    ///
    /// Details: `nask://reference/op`
    #[command(after_long_help = r#"Examples:
  nask edit <target> --expect-version <token> --range 30 32 --content "New text"
  nask edit <target> --expect-version <token> --section "Example/Summary" --content @summary.md
  nask edit <target> --expect-version <token> --kind search_replace --anchor "old" --content "new""#)]
    //
    // Stays CLI-local (see mcp EditArgs) — the CLI binds ops via flags
    // or a stdin/`@file` batch payload, the wire via a typed operations
    // array (argv transport rule).
    Edit {
        /// Target reference: doc id/file stem/documented path, issue
        /// id, or a plain Markdown path under the vault.
        target: String,
        /// Expect-version token for the target's current bytes
        /// (`-` reads it from stdin). Required for every operation
        /// except the `search_replace` anchor-only opt-out: with
        /// `--anchor-only` and no token, the live unique anchor is the
        /// only freshness carrier; a SUPPLIED token is still enforced.
        #[arg(long = "expect-version", required_unless_present = "anchor_only")]
        expect_version: Option<String>,
        /// Operation kind: insert | update | replace | delete |
        /// `search_replace` (a UNIQUE `--anchor` replaced by
        /// `--content`, exact-first then tolerant; the other kinds are
        /// coordinate splices).
        #[arg(long, default_value = "update")]
        kind: String,
        /// Anchor-only opt-out for `--kind search_replace`: run under
        /// the live unique anchor as the only freshness carrier,
        /// without an `--expect-version` token. Valid only for
        /// `search_replace`; an ambiguous or missing anchor still
        /// rejects loudly, and a supplied token is still enforced.
        #[arg(long)]
        anchor_only: bool,
        /// 1-based inclusive line range for the operation
        /// (e.g. `--range 1 5`); for insert, one cursor line
        /// (`line_count + 1` addresses EOF). Mutually exclusive with
        /// `--section`.
        #[arg(long, num_args = 2, value_names = ["LO", "HI"], conflicts_with = "section")]
        range: Option<Vec<usize>>,
        /// Root-anchored section path selector for the operation
        /// (heading titles, matched exactly, first match wins),
        /// `/`-separated from root to the selected heading, e.g.
        /// `--section Example/Summary`. A `/` inside a heading TITLE
        /// is spelled with a doubled slash: a heading `A/B` is
        /// addressed as `--section A//B`. Mutually exclusive with
        /// `--range`.
        #[arg(long, value_name = "PATH", conflicts_with = "range")]
        section: Option<String>,
        /// The unique anchor string for `--kind search_replace`
        /// (prose fast-follow): exact-first, then the whitespace/
        /// similarity tolerant tier.
        #[arg(long)]
        anchor: Option<String>,
        /// Replacement or insertion payload for `--content <CONTENT>`:
        /// `-` for stdin, or `@file` (never argv). Delete operations
        /// ignore it.
        #[arg(long = "content")]
        content: Option<String>,
        /// Multiple operations as a JSON array on stdin (`-`) or from a
        /// file (`@path`) — the batch form of the MCP `edit` tool's
        /// `operations` array. Each element: `{"kind", "range"|"section",
        /// "text"}`. Mutually exclusive with the single-op flags.
        #[arg(long, conflicts_with_all = ["kind", "range", "section", "content"])]
        batch: Option<String>,
        /// Validate and report without writing anything. A changed batch
        /// returns the post-prepare candidate text and the same delta
        /// warnings as apply (under `conformance.writes: block` a newly
        /// introduced finding refuses the simulation as it refuses the
        /// write) under the pre-edit snapshot version. The delegated ops
        /// (`category_set`, the supersedes and deps pairs, the line trio)
        /// are not simulated — each emits one structured `NOT-SIMULATED`
        /// warning, its `elements` report keeps `changed: false` with no
        /// details note, and no `ops` verdict is synthesised; `--kind
        /// search_replace` rejects `--dry-run` with the op-0 rejection
        /// envelope carrying the target's current version.
        #[arg(long)]
        dry_run: bool,
        /// Emit typed JSON (field names match the MCP `edit` tool).
        #[arg(long)]
        json: bool,
        /// Include the resulting document text in `--json` output. By
        /// default `--json` omits `text` and reports `text_omitted: true`
        /// (the human output always prints the resulting text). With
        /// `--dry-run`, the flag returns the post-prepare candidate.
        #[arg(long)]
        include_text: bool,
    },
    // The unified soft-delete face (the delete/restore pair). The token
    // on delete is mandatory.
    /// Soft-delete a doc or issue into trash (recoverable via `restore`).
    /// The unified CLI face of the MCP `delete` tool: a
    /// doc resolves to the vault's trash directory, an issue compacts to
    /// the vault's trash archive, and the target's current version token
    /// is required — any surface that serves it works.
    Delete {
        /// Target reference: doc id/file stem/documented path, or issue
        /// id (the same resolution as `read`). Only live docs and issues
        /// are deletable.
        target: String,
        /// Version token for the target's current bytes.
        #[arg(long = "expect-version")]
        expect_version: String,
        /// Emit typed JSON (field names match the MCP `delete` tool).
        #[arg(long)]
        json: bool,
    },
    // The unified restore face (the delete/restore pair), with the
    // tokenless exemption.
    /// Restore a trashed doc or issue (the undo of `delete`). The
    /// unified CLI face of the MCP `restore` tool: a doc
    /// moves back from the vault's trash directory to the docs tree, an
    /// issue is rehydrated from its trash archive record. Takes NO
    /// version token — the reverse of an already-tokened delete;
    /// immutable full-snapshot trash records plus the `Exists` guard and
    /// the atomic prune that refuses a concurrent re-trash are the
    /// concurrency controls.
    Restore {
        /// Target reference: the id (or, for a doc, the original stem)
        /// of the trashed doc or issue.
        target: String,
        /// Emit typed JSON (field names match the MCP `restore` tool).
        #[arg(long)]
        json: bool,
    },
    /// Doc operations (typed Markdown documents)
    ///
    /// Details: `nask://guide/docs`
    Doc {
        /// The doc subcommand to run.
        #[command(subcommand)]
        command: DocCommands,
    },
    /// Issue operations (in-repo issue tracking)
    ///
    /// Details: `nask://guide/issues`
    Issue {
        /// The issue subcommand to run.
        #[command(subcommand)]
        command: IssueCommands,
    },
    /// Search the knowledge base (docs + issues) with a DSL query.
    ///
    /// The DSL supports frontmatter-field scoping, boolean operators,
    /// and markdown-structure operators — the combined counterpart of
    /// `doc query` (docs only) and `issue query` (issues only).
    ///
    /// Exit codes: 0 = matches found, 1 = no matches, 2 = error
    /// (rg-style, CI-friendly).
    ///
    /// Details: `nask://reference/query-dsl`
    #[command(after_long_help = r#"Examples:
  nask search 'status:open'
  nask search 'links:[[ARCH-0001]]'
  nask search --explain 'section:"Design"'"#)]
    //
    // Stays CLI-local (see mcp SearchArgs) — same limit/query
    // divergence as `doc query`.
    Search {
        /// Maximum number of results returned (the vault may contain more;
        /// 0 is rejected loudly)
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Suppress the "(no matches)" message (exit code still reports)
        #[arg(long)]
        quiet: bool,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
        /// Show the parsed DSL structure
        #[arg(long)]
        explain: bool,
        /// Query DSL string: field:value, boolean AND/OR/NOT, parens,
        /// phrase, section:"Title", `links:[[id]]`, code:lang.
        /// Empty matches everything.
        query: String,
    },
    /// Vault-scoped operator commands: facts, overview, index maintenance,
    /// validation, and health.
    ///
    /// `info` and `overview` are read-only reports; `index` manages the
    /// derived full-text search index. The group is the single home for
    /// operations that act on the vault as a whole.
    ///
    /// Details: `nask://guide/overview`
    #[command(
        flatten_help = true,
        arg_required_else_help = true,
        subcommand_required = true
    )]
    Vault {
        /// The vault subcommand to run.
        #[command(subcommand)]
        command: VaultCommands,
    },
    /// Run the MCP server — stdio by default, streamable HTTP with
    /// `--http`.
    ///
    /// Details: `nask://guide/mcp`
    Mcp {
        /// Serve over streamable HTTP instead of stdio.
        #[arg(long)]
        http: bool,
        /// Address to bind in HTTP mode.
        #[arg(
            long,
            value_name = "ADDR",
            default_value = "127.0.0.1",
            requires = "http"
        )]
        bind: std::net::IpAddr,
        /// Port to bind in HTTP mode.
        #[arg(long, value_name = "N", default_value_t = 8300, requires = "http")]
        port: u16,
        /// Additional allowed Host values for HTTP mode, comma-separated
        /// (for example `myhost:8300`); the loopback defaults stay allowed.
        #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "http")]
        allowed_hosts: Vec<String>,
        /// Allowed browser Origin values for HTTP mode, comma-separated
        /// (for example `http://myhost:8300`); setting any enables Origin
        /// validation for requests that carry one.
        #[arg(long, value_name = "LIST", value_delimiter = ',', requires = "http")]
        allowed_origins: Vec<String>,
    },
    /// Fetch a served MCP resource by URI via the `get` subcommand.
    ///
    /// `nask resource get <uri>` prints the actual served resource
    /// body — the 1:1 CLI counterpart of the MCP `resource_get` tool.
    /// Note this is NOT `nask config schema`, which prints the
    /// nask.yaml editor JSON Schema.
    Resource {
        /// The resource subcommand to run.
        #[command(subcommand)]
        command: ResourceCommands,
    },
    /// Generate a shell completion script (bash, elvish, fish, powershell,
    /// zsh)
    ///
    /// Details: `nask://reference/cli`
    Completion {
        /// The shell to generate completion for
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
}

/// `vault` umbrella subcommands: info, overview, index (status/rebuild),
/// and the validation family (lint, validate, doctor).
#[derive(Subcommand)]
pub enum VaultCommands {
    /// Show vault facts: root path, doc/issue counts (with the
    /// `managed_paths:` register breakdown), embedded-block parser mode,
    /// the auto-index toggle, and the effective workflow (status machine
    /// plus issue type map) — the CLI counterpart of the MCP
    /// `vault_info` tool (1:1 parity).
    ///
    /// This CLI face prints the human report only: it takes no `--json`
    /// flag — the structured payload is served by the MCP `vault_info`
    /// tool. Details: `nask://guide/overview`
    Info,
    /// Show the deterministic vault overview: doc-type and source
    /// counts, issue-status distribution, archive and orphan/dangling
    /// totals, top linked clusters, and the link-integrity summary.
    ///
    /// No LLM — the counts ARE the summary, derived from the versioned
    /// graph/index state. The MCP counterpart is the `read` tool's
    /// `overview` view.
    Overview,
    /// Manage the derived full-text search index.
    Index {
        /// The index subcommand to run.
        #[command(subcommand)]
        command: VaultIndexCommands,
    },
    /// Archive lifecycle: hydrate records back to markdown, and the
    /// read-only list/inspect/verify reports.
    ///
    /// `hydrate` materializes chosen archived ids from their PARSED
    /// records (slug, comments, history, linked commits, and hand-added
    /// fields intact) and leaves the record in place — the live file
    /// shadows it. `list`, `inspect`, and `verify` are report-only.
    Archive {
        /// The archive subcommand to run.
        #[command(subcommand)]
        command: VaultArchiveCommands,
    },
    /// Format markdown files with the fix-based engine: apply every
    /// available fix (markdown rules, rumdl `MD0xx`) to the vault or to
    /// specific files.
    ///
    /// Only what a fix changes is rewritten — the document is never
    /// re-serialized, so untouched bytes stay byte-identical — and a file
    /// whose managed ranges (`## History`, `## Comments`, `## Related`,
    /// folded tails, managed frontmatter) would change is refused, never
    /// rewritten. A fix pass that does not converge, introduces new
    /// findings, or fails validation is refused for that file and
    /// reported as a conflict.
    ///
    /// Exit codes: 0 = clean, or every changed file written; 1 = changes
    /// pending in check mode, or conflicts; 2 = error.
    ///
    /// The default scope is every doc and issue, walked with the vault
    /// `.rumdl.toml` settings applied (rule lists, `[MD060]`,
    /// `respect-gitignore`, `exclude` globs). `--check` reports what
    /// would change without writing; `--diff` prints a unified diff per
    /// changed file and implies `--check`; `--dry-run` is an alias of
    /// `--check`; `--rules` restricts the fix pass to the named rule
    /// ids; `--no-exclude` also formats files matched by the `exclude`
    /// globs.
    Fmt {
        /// Files to format (a docs-tree, issues-tree or registered path,
        /// relative to the vault root; a directory recurses). Default:
        /// every doc and issue.
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Report what would change without writing anything; exit 1
        /// when any file would change.
        #[arg(long)]
        check: bool,
        /// Print a unified diff for every changed file (implies
        /// `--check`).
        #[arg(long)]
        diff: bool,
        /// Alias of `--check`.
        #[arg(long)]
        dry_run: bool,
        /// Restrict the fix pass to these markdown rule ids
        /// (comma-separated or repeated; canonical ids or aliases; an
        /// unknown id is an error). Default: every active rule.
        #[arg(long, value_name = "ID", value_delimiter = ',')]
        rules: Vec<String>,
        /// Also format files matched by the vault `.rumdl.toml`
        /// `exclude` globs.
        #[arg(long)]
        no_exclude: bool,
        /// Emit typed JSON (counts, conflicts, and per-file rows).
        #[arg(long)]
        json: bool,
    },
    /// Lint the vault (or specific files): markdown rules (rumdl `MD0xx`),
    /// embedded blocks (mermaid/katex/math/plantuml/gantt), and nask-native
    /// checks (frontmatter schema, doc conformance — SECTIONS + FRONTMATTER
    /// — wikilinks, issue layout, supersedes/related-issues and
    /// dependency-edge consistency, `<details>` blocks).
    ///
    /// Exit codes: 0 = clean, 1 = findings, 2 = error.
    ///
    /// The default scope is every doc, issue and resolvable
    /// `managed_paths:` register file; stale register entries are reported
    /// as findings, and a scoped call stays scoped to the paths it names.
    /// A registered file validates against its declared type: the derived
    /// `{type, title}` field set and the type's section manifest.
    ///
    /// Doc conformance checks each doc against its type's manifest
    /// (`sections:` + `field_type` from the built-in schema — the schema
    /// is compiled into the binary, never read from disk): a missing
    /// required section is an error by default, an empty required section
    /// a warning, and unknown extra sections are allowed — all
    /// configurable under `conformance:` in `.nask/nask.yaml` (`sections`,
    /// `frontmatter`, `frontmatter_duplicate`, `frontmatter_style`,
    /// `empty_section`, `relissue`, `reltarget`, `supersede_cycle`,
    /// `supersede_orphan`, `supersede_self`, `supersede_symmetry`,
    /// `supersede_adr`, `adr_identity`, `blocked_cycle`, `blocked_orphan`,
    /// `blocked_self`, `details_summary` severities: error | warn |
    /// silent; `strict: true` flags extra sections). Frontmatter
    /// YAML-syntax findings (duplicate keys, YAML-1.1 ambiguous bare
    /// scalars, non-string keys) ride the same FRONTMATTER rule with their
    /// own severities.
    ///
    /// The supersedes rules flag hand-edited `supersedes` /
    /// `superseded_by` / `related_issues` frontmatter: cycles (with the
    /// path), ids that resolve to nothing (deleted issues get a distinct
    /// message), self-links, asymmetric `supersedes/superseded_by` pairs
    /// (warn by default), and non-monotonic ADR chains. Tool-written state
    /// is consistent by construction and lints clean.
    ///
    /// The dependency rules flag hand-edited `blocked_by` / `blocks`
    /// frontmatter: cycles (with the path), ids that resolve to nothing
    /// (deleted issues get a distinct message), and self-edges.
    /// Closed/archived targets resolve by design, and tool-written state
    /// lints clean.
    ///
    /// DETAILS findings cover `<details>` blocks: an unterminated block,
    /// a stray `</details>`, and an unclosed `<summary>` are errors; a
    /// block without `<summary>` warns (severity `details_summary`).
    ///
    /// Markdown rules honor a vault-root `.rumdl.toml` `[global]` section
    /// (enable / disable / extend-disable / extend-enable, "all" keyword
    /// included) and the `[MD060]` per-rule section (enabled / style /
    /// aligned-delimiter); without one, a curated default set is used
    /// that matches nask's canonical document format: six rules stay
    /// disabled — MD012/013/025/033/072/082 — and the opt-in rules MD060
    /// (table format, `compact` style — the shape the table ops write),
    /// MD070 (nested fence collisions), MD073 (TOC validation), MD080
    /// (heading anchor collisions at H1/H2 — `levels = [1, 2]`, so the
    /// canonical repeatable `###` subsections never collide), MD083
    /// (mojibake), MD084 (invisible characters), MD085 (paragraph
    /// continuation indent) and MD088 (look-alike quotes) are curated
    /// default-on. The `.rumdl.toml` `exclude` globs (vault-relative,
    /// rumdl's globset dialect) gate the markdown rules only: an
    /// excluded file yields no markdown findings, matching the `rumdl
    /// check` prek hook, while the nask-native checks still run on it —
    /// hygiene debt in excluded subtrees stays visible. Other per-rule
    /// options and `respect-gitignore` are not honored in v1.
    Lint {
        /// Files to lint (a docs-tree, issues-tree or registered path,
        /// relative to the vault root). Default: every doc, issue and
        /// resolvable `managed_paths:` register file, with stale register
        /// entries reported as findings.
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Emit typed JSON (per-file reports; field names match the MCP
        /// `validate` tool's `findings`)
        #[arg(long)]
        json: bool,
    },
    /// Validate the vault against the schema and lint it
    ///
    /// The default scope is every doc, issue and resolvable
    /// `managed_paths:` register file; stale register entries are reported
    /// as findings, and a scoped call stays scoped to the paths it names.
    /// Schema validation checks every doc and issue against its type's
    /// manifest (required fields and field types); a registered file
    /// validates against its declared type with the derived `{type, title}`
    /// field set and the type's section manifest. The lint pass reports
    /// per-file markdown rules (rumdl `MD0xx`), embedded-block validation,
    /// and the nask-native checks (frontmatter schema, doc conformance,
    /// wikilinks, issue layout, supersedes/related-issues consistency,
    /// `<details>` blocks) — the same data `nask vault lint` prints.
    ///
    /// The gate is the aggregate of both channels: 0 = no violations and
    /// no findings, 1 = at least one violation or finding, 2 = error.
    /// Findings are stated in the human output when they exist.
    /// `--schema-only` restores the schema-only gate (findings are still
    /// reported).
    ///
    /// Payload sizing: naming a `PATH` is the uncapped canonical report
    /// (and the recommended way to ask "is this file fine?"); the
    /// whole-vault default prints at most 20 findings-carrying file
    /// reports plus the whole-set counts, with a truncation pointer, so
    /// the default answer stays answerable. `--json` is the uncapped
    /// canonical report too — the sample cap applies to the human
    /// default only.
    ///
    /// The MCP `validate` tool returns the same envelope
    /// (`validated` / `violations` / `findings`); its unscoped call
    /// applies the same sample cap, with `findings_count` and
    /// `findings_truncated` describing the whole set.
    ///
    /// Details: `nask://guide/validation`
    #[command(after_long_help = r#"Examples:
  nask vault validate
  nask vault validate docs/guide/overview.md
  nask vault validate --json --findings-only"#)]
    Validate {
        /// Files to validate and lint (a docs-tree, issues-tree or
        /// registered path, relative to the vault root; a directory
        /// recurses). Default: every doc, issue and resolvable
        /// `managed_paths:` register file, with stale register entries
        /// reported as findings.
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Emit typed JSON (the same envelope as the MCP `validate`
        /// tool): the uncapped canonical report — the sample cap applies
        /// to the human default only
        #[arg(long)]
        json: bool,
        /// JSON mode: keep only files with lint findings or failing blocks
        /// (clean-file reports are omitted; the `validated` count is
        /// unchanged)
        #[arg(long, requires = "json")]
        findings_only: bool,
        /// Gate on schema violations only: lint findings are reported but
        /// do not change the exit code (the pre-consolidation gate).
        #[arg(long)]
        schema_only: bool,
    },
    /// Diagnose vault health, or repair it with the `fix` subcommand.
    ///
    /// The bare command runs every check and reports; exit 0 = healthy,
    /// 1 = findings, 2 = error. `fix` applies the repair catalogue and
    /// exits 0 only when no findings remain (1 when any remain, 2 on
    /// error). The MCP counterpart of `fix` is the `doctor_fix` tool.
    ///
    /// Details: `nask://guide/validation`
    Doctor {
        /// Emit typed JSON (checks + repairs)
        #[arg(long)]
        json: bool,
        /// The optional repair subcommand.
        #[command(subcommand)]
        command: Option<VaultDoctorCommands>,
    },
    /// List the served MCP resources — the CLI-only porcelain over the
    /// same listing the protocol's `resources/list` channel serves.
    Resources {
        /// The resource subcommand to run.
        #[command(subcommand)]
        command: VaultResourcesCommands,
    },
}

/// `vault resources` subcommands.
#[derive(Subcommand)]
pub enum VaultResourcesCommands {
    /// List every served resource: the guide, reference, and config
    /// pages from the page registry, the effective schema
    /// (`nask://schema`), and this vault's concrete template resources
    /// — the same entries the protocol's `resources/list` channel
    /// serves.
    ///
    /// The default human output prints one `uri  title  mimeType` row
    /// per entry; the `--json` entries carry the full listing fields,
    /// including each page's audience and priority.
    List {
        /// Emit typed JSON (the listing entries as served, including
        /// audience and priority, plus the entry count)
        #[arg(long)]
        json: bool,
    },
}

/// `vault doctor fix` subcommand flags.
#[derive(Subcommand)]
pub enum VaultDoctorCommands {
    /// Repair the vault: apply the doctor repair catalogue.
    ///
    /// Exits 0 only when no findings remain after the repairs, 1 when
    /// findings remain, 2 on error. Every action is idempotent: a second
    /// run over the same state performs no content writes.
    ///
    /// Details: `nask://guide/validation`
    #[command(after_long_help = r#"Examples:
  nask vault doctor fix --dry-run
  nask vault doctor fix
  nask vault doctor fix --only sections"#)]
    Fix {
        /// Files to repair (paths under docs/ or issues/, relative to the
        /// vault root; a directory recurses). Paths select the document
        /// scope: only the `sections` area runs; combining paths with a
        /// vault-level `--only` area is an error.
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Restrict the run to a repair area (repeatable). Omitted =
        /// every area.
        #[arg(long, value_enum, value_name = "AREA")]
        only: Vec<DoctorAreaChoice>,
        /// Plan the repairs and report without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Strip template-verbatim placeholder prose from existing
        /// sections (destructive), in addition to the section backfill.
        #[arg(long)]
        skeleton_only: bool,
        /// Emit typed JSON (checks + repairs)
        #[arg(long)]
        json: bool,
    },
}

/// The `doctor fix --only` repair-area choices (nine areas, 1:1
/// with the repair catalogue).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum DoctorAreaChoice {
    /// Pin the effective status/workflow config explicitly.
    Workflow,
    /// Normalize retired `tools:` names and rewrite `nask.yaml`.
    Gating,
    /// Move loose/mismatched issues into their status directories and
    /// scaffold the machine's missing status directories.
    Layout,
    /// Rename legacy `<ID>.md` issue stems to `<ID>-<slug>.md`.
    Slugs,
    /// Backfill missing required sections (and strip template-verbatim
    /// prose under `--skeleton-only`).
    Sections,
    /// Move legacy flat templates into the split layout.
    Templates,
    /// Compact dirty or structurally broken closed archives.
    Archive,
    /// Repair the in-place register: remove stale or gitignored entries
    /// and rekey same-file case mismatches, touching `.nask/nask.yaml`
    /// only.
    Managed,
    /// Rebuild the derived full-text index.
    Index,
}

impl DoctorAreaChoice {
    /// The core repair-area value.
    #[must_use]
    pub const fn into_area(self) -> nask_core::doctor::DoctorArea {
        match self {
            Self::Workflow => nask_core::doctor::DoctorArea::Workflow,
            Self::Gating => nask_core::doctor::DoctorArea::Gating,
            Self::Layout => nask_core::doctor::DoctorArea::Layout,
            Self::Slugs => nask_core::doctor::DoctorArea::Slugs,
            Self::Sections => nask_core::doctor::DoctorArea::Sections,
            Self::Templates => nask_core::doctor::DoctorArea::Templates,
            Self::Archive => nask_core::doctor::DoctorArea::Archive,
            Self::Managed => nask_core::doctor::DoctorArea::Managed,
            Self::Index => nask_core::doctor::DoctorArea::Index,
        }
    }
}

/// `vault index` subcommands: status and rebuild.
#[derive(Subcommand)]
pub enum VaultIndexCommands {
    /// Report the derived index state: built (with the document count),
    /// or the shared staleness hint naming the rebuild command.
    Status,
    /// Rebuild the full-text search index on demand.
    ///
    /// Rebuilds the derived index under `.nask/index/` from the vault
    /// sources and reports the indexed document count and elapsed time.
    /// The rebuild is forced (a fresh index is rebuilt too), idempotent,
    /// and safe by construction: only derived state is written, never
    /// vault content. Concurrent runs — and search-path refreshes —
    /// serialize on the index-build lock.
    ///
    /// Use it when a search warns that the index is stale, after bulk
    /// writes, or to repair a corrupt index. The MCP counterpart is the
    /// `reindex` tool (1:1 parity).
    Rebuild {
        /// Emit typed JSON (field names match the MCP `reindex` tool)
        #[arg(long)]
        json: bool,
    },
}

/// The `vault archive list --scope` choices: which archive logs the
/// command reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum ArchiveScopeChoice {
    /// The closed logs only.
    Closed,
    /// The trash logs only.
    Trash,
    /// The closed and the trash logs.
    #[default]
    All,
}

impl From<ArchiveScopeChoice> for nask_core::archive::ArchiveScope {
    fn from(choice: ArchiveScopeChoice) -> Self {
        match choice {
            ArchiveScopeChoice::Closed => Self::Closed,
            ArchiveScopeChoice::Trash => Self::Trash,
            ArchiveScopeChoice::All => Self::All,
        }
    }
}

/// `vault archive` subcommands: hydrate (the operator projection back to
/// markdown) and the read-only list/inspect/verify reports.
#[derive(Subcommand)]
pub enum VaultArchiveCommands {
    /// Materialize archived issues back to markdown files.
    ///
    /// Each chosen id's effective archive record (its last snapshot with
    /// every delta folded in line order) is written to its canonical
    /// markdown path `issues/<stored-status>/<id>-<slug>.md` — the PARSED
    /// record is the source of truth, so the slug, comments, history,
    /// linked commits, and hand-added fields survive verbatim. The archive
    /// record is kept (the live file shadows it; "markdown wins" on read)
    /// and no status changes: `reopen` remains the status transition.
    ///
    /// The whole request is classified before any write: an unknown or
    /// trashed id, a live-file collision, or an `archive.hydrate_statuses`
    /// denial refuses the batch. `--if-missing` turns a collision into a
    /// no-op; `--force` overwrites the live file through the canonical
    /// writer and bypasses the policy gate. Exit codes: 0 = hydrated (or
    /// planned with `--dry-run`); 1 = every id already live with
    /// `--if-missing`; 2 = refusal/error. The MCP counterpart is the
    /// `archive_hydrate` tool.
    Hydrate {
        /// Issue ids to hydrate (at least one)
        #[arg(required = true, value_name = "ID")]
        ids: Vec<String>,
        /// Overwrite a live file (through the canonical writer) and
        /// bypass the `archive.hydrate_statuses` policy gate
        #[arg(long)]
        force: bool,
        /// Skip ids whose live file already exists (a bulk re-run no-op)
        #[arg(long = "if-missing")]
        if_missing: bool,
        /// Plan the hydrate without writing anything
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Emit typed JSON (field names match the MCP `archive_hydrate`
        /// tool)
        #[arg(long)]
        json: bool,
    },
    /// List the effective archived records (read-only).
    ///
    /// One row per archived id across the selected logs, with its stored
    /// status, project, effective `updated_at`, record counts (snapshots
    /// and folded deltas), and whether a live markdown file shadows it.
    ///
    /// A closed-log row arrives with the status the record held when it
    /// was archived: `closed` arrived by a close; any other stored status
    /// in a closed log is residue — archived under a status outside the
    /// current archive statuses, cleared by `vault archive hydrate`
    /// followed by a status transition. A trash-log row arrived by
    /// deletion and carries the status the issue held at deletion; recover
    /// it with `vault restore`. An id present in both a closed and a trash
    /// log is listed once, as its trash row. By default every closed and
    /// trash log is read; `--scope` narrows the set. Exit codes: 0 = rows;
    /// 1 = no match; 2 = error.
    List {
        /// Which archive logs to read: `closed`, `trash`, or `all`
        #[arg(
            long,
            value_enum,
            value_name = "SCOPE",
            default_value_t = ArchiveScopeChoice::All
        )]
        scope: ArchiveScopeChoice,
        /// Only records whose stored status equals this value
        #[arg(long, value_name = "STATUS")]
        status: Option<String>,
        /// Only records carrying this project
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
        /// Only this issue id
        #[arg(long, value_name = "ID")]
        id: Option<String>,
        /// Lower bound on the effective `updated_at` (RFC3339 or
        /// `YYYY-MM-DD`)
        #[arg(long, value_name = "TIME")]
        since: Option<String>,
        /// Upper bound on the effective `updated_at` (RFC3339 or
        /// `YYYY-MM-DD`; a date covers the whole UTC day)
        #[arg(long, value_name = "TIME")]
        until: Option<String>,
        /// Print per-log counts, sizes, and dirty ratios with the closed
        /// archive's size-and-bound block (per-status counts, per-segment
        /// bytes against the bound, rotation state, seal count, and
        /// residue) instead of rows; the block describes the closed archive
        /// and ignores `--scope`
        #[arg(
            long,
            conflicts_with_all = ["status", "project", "id", "since", "until", "limit", "offset"]
        )]
        summary: bool,
        /// Maximum rows printed (default: all; 0 is rejected loudly)
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Skip this many rows before the limit
        #[arg(long, value_name = "N")]
        offset: Option<usize>,
        /// Emit typed JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect one archived id (read-only).
    ///
    /// Reports every archive line for the id (log, line, generation,
    /// and whether its stored content hash matches the canonical line),
    /// the effective digest, the shadow state (a live markdown file
    /// exists), and the linked-commit capture. Exit codes: 0 = found;
    /// 1 = not found; 2 = error.
    Inspect {
        /// Issue id
        id: String,
        /// Emit typed JSON
        #[arg(long)]
        json: bool,
    },
    /// Verify archive integrity (read-only, report-only).
    ///
    /// Parses every line of the closed and trash logs, recomputes every
    /// stored content hash (catching silent corruption the parse-only
    /// check misses), classifies record generations, detects orphan
    /// deltas, duplicate chains, and cross-log id overlap, and reports
    /// per-log counts, sizes, and dirty ratios. Nothing is rewritten —
    /// repair stays manual. Exit codes: 0 = clean; 1 = findings;
    /// 2 = error.
    Verify {
        /// Verify this log (default: every closed and trash log)
        ///
        /// A closed-log path — the current `closed.jsonl` or any sealed
        /// `closed-<YYYY>-<MM>-<NNN>.jsonl` segment — verifies the WHOLE
        /// logical log in fold order (segments ascending, then the current
        /// file), not one file. A name that does not exist, or a file
        /// outside the archive's discovery pattern, is a usage error and is
        /// never read.
        #[arg(long, value_name = "PATH")]
        log: Option<std::path::PathBuf>,
        /// Emit typed JSON
        #[arg(long)]
        json: bool,
    },
}

/// Config subcommands: list, get, effective, where, check, set, unset,
/// schema, edit.
#[derive(Subcommand)]
pub enum ConfigCommands {
    /// List every known key with its resolved value and source
    ///
    /// Prints one row per registry key: the resolved value (default,
    /// file, or environment), the source, and the set-ability verdict.
    /// Unknown top-level keys are shown as `unrecognized`.
    ///
    /// The MCP counterpart is the `config` tool's `list` action.
    List {
        /// Emit typed JSON (field names match the MCP `config` tool)
        #[arg(long)]
        json: bool,
        /// Only keys present in the config file
        #[arg(long)]
        file_only: bool,
    },
    /// Show one key: value, raw YAML, default, source, and set verdict
    ///
    /// Unknown keys error loudly and list close matches.
    Get {
        /// Dotted key, e.g. `index.auto` or
        /// `doc_sections.default.history`
        key: String,
        /// Emit typed JSON (field names match the MCP `config` tool)
        #[arg(long)]
        json: bool,
        /// Print only the raw YAML value (no metadata)
        #[arg(long)]
        raw: bool,
    },
    /// Show the resolved runtime view: machine, archive, gating, schema
    ///
    /// What nask actually enforces: the resolved status machine, archive
    /// policy, index/graph/lint modes, the enabled and disabled tool set,
    /// and the effective schema's type lists.
    Effective {
        /// Emit typed JSON (field names match the MCP `config` tool)
        #[arg(long)]
        json: bool,
    },
    /// Show discovery facts: vault root, config path, env overrides
    Where {
        /// Emit typed JSON (field names match the MCP `config` tool)
        #[arg(long)]
        json: bool,
    },
    /// Validate the current config (never writes; exit 1 on findings)
    ///
    /// Runs every loader against the file — the same validate-the-result
    /// seam `set`/`unset` use before writing.
    Check {
        /// Emit typed JSON (field names match the MCP `config` tool)
        #[arg(long)]
        json: bool,
    },
    /// Set a scalar key (validate-the-result, lossless patch, token CAS)
    ///
    /// `--add` / `--remove` manage list keys (e.g.
    /// `disabled_templates`). Structured and layout-affecting keys
    /// (`doc_types:`, `tools:`, `paths:`, ...) are refused with the
    /// reason — edit the file for those. The `--expect-version` token is
    /// the config file's current version, printed by `nask config list`,
    /// `nask config get` and `nask config where`.
    ///
    /// Details: `nask://config/overview`
    #[command(after_long_help = r#"Examples:
  nask config set index.auto false --expect-version <token>
  nask config set conformance.strict true --expect-version <token>
  nask config set disabled_templates adr --add --expect-version <token>"#)]
    Set {
        /// Dotted key, e.g. `index.auto`
        key: String,
        /// The value (YAML scalar semantics) or the list item with
        /// `--add`/`--remove`
        value: String,
        /// Append one item to a list-managed key
        #[arg(long, conflicts_with = "remove")]
        add: bool,
        /// Remove one item from a list-managed key
        #[arg(long, conflicts_with = "add")]
        remove: bool,
        /// Validate and report without writing
        #[arg(long)]
        dry_run: bool,
        /// Version token for the config file's current bytes (`nask
        /// config list` prints it); a stale token rejects loudly
        #[arg(long = "expect-version")]
        expect_version: String,
        /// Emit typed JSON (field names match the MCP `config_set` tool)
        #[arg(long)]
        json: bool,
    },
    /// Remove a key (defaults resume)
    Unset {
        /// Dotted key, e.g. `index.auto`
        key: String,
        /// Validate and report without writing
        #[arg(long)]
        dry_run: bool,
        /// Version token for the config file's current bytes
        #[arg(long = "expect-version")]
        expect_version: String,
        /// Emit typed JSON (field names match the MCP `config_set` tool)
        #[arg(long)]
        json: bool,
    },
    /// Print or install the JSON Schema (Draft 7) for `nask.yaml`.
    ///
    /// The schema powers editor autocomplete and validation via
    /// yaml-language-server (`yaml.schemas`). Editor tooling is
    /// host-side configuration, not an agent-facing knowledge-base
    /// operation — so there is no MCP tool for this subcommand.
    #[command(group(
        clap::ArgGroup::new("config_schema_action")
            .args(["print", "install"])
            .required(true)
            .multiple(false)
    ))]
    Schema {
        /// Emit the nask.yaml JSON Schema (Draft 7) to stdout. Works
        /// without a vault — the schema is static per the config
        /// surface (`doc_types` overrides change the effective
        /// conformance schema served at <nask://schema>, not this
        /// document).
        #[arg(long)]
        print: bool,
        /// Write `.nask/nask-schema.json` and merge `.vscode/settings.json`
        /// with the `yaml.schemas` mapping (preserves other keys). Runs
        /// in a vault; the settings file lives at the vault root.
        #[arg(long)]
        install: bool,
    },
    /// Open `.nask/nask.yaml` in $EDITOR and validate the result.
    ///
    /// The interactive escape hatch for the structured keys `set`
    /// refuses. After the editor exits, the file is checked with every
    /// loader and findings are reported (the edit itself is not
    /// rejected — you own the file).
    Edit,
}

/// Doc subcommands: create, show, list, query, links, delete, edit,
/// codeblock, comment, import.
#[derive(Subcommand)]
pub enum DocCommands {
    /// Create a typed doc from a template
    ///
    /// Details: `nask://guide/docs`
    #[command(after_long_help = r#"Examples:
  nask doc create --type doc --title "First document"
  nask doc create --type raw --title "Agent guide" --path AGENTS.md
  nask doc create --type research-note --title "Transport research" --category tooling"#)]
    //
    // Stays CLI-local (see mcp DocCreateArgs) — `--body-file` (argv
    // transport rule) + `--field KEY=VALUE` pairs vs the wire's `body`
    // string + JSON-value `fields` map.
    Create {
        /// Doc type: a built-in schema type (e.g. `adr`, `doc`,
        /// `research-note` — the base schema is compiled into the
        /// binary, never read from disk) or a custom type registered
        /// via `doc_types:` in nask.yaml. Custom types need a matching
        /// template at `.nask/templates/docs/<type>/<type>.md`;
        /// unknown names error listing the valid types
        #[arg(long = "type")]
        doc_type: String,
        /// Doc title (also used for the slugged file name)
        #[arg(long)]
        title: String,
        /// Research category for `research-note` docs: the
        /// `docs/research/<category>/` subdir (default `projects`)
        #[arg(long)]
        category: Option<String>,
        /// Read the body from a file, or `-` for stdin (never argv)
        #[arg(long = "body-file")]
        body_file: Option<String>,
        /// Destination, vault-root-relative: a value ending in `.md`
        /// names the file, a value ending in `/` names the directory (the
        /// file name derives from the title), and `./` names the vault
        /// root. Omitting it lands the document at the type's place in
        /// the docs tree. Inside the docs tree the file is a nask doc
        /// with frontmatter; outside both content roots it is registered
        /// in `nask.yaml` and written without frontmatter, so the type's
        /// mandatory fields must lie within `type` and `title`
        #[arg(long, value_name = "PATH")]
        path: Option<String>,
        /// Extra frontmatter field `KEY=VALUE` (repeatable; values parse
        /// as YAML scalars — `sprint=12` is an int; reserved keys are
        /// rejected loudly; wins over template defaults)
        #[arg(long, value_name = "KEY=VALUE")]
        field: Vec<String>,
    },
    /// Show a doc (frontmatter + body)
    Show {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::DocRefParams,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
    },
    /// Numbered read surface for the edit loop: 1-based lines in
    /// full-document coordinates with a `version:` token binding a
    /// subsequent edit batch.
    ///
    /// Returns the numbered lines with their terminator marker, the
    /// deepest `section:` path, and the `protected:` flag. Text is
    /// byte-exact except where a line is capped: numbered lines are
    /// capped at 2,000 characters per line, so a longer line carries
    /// `text_truncated: true` in JSON and a `[truncated]` marker in
    /// human output while edits still address the original text. The
    /// default read mode (`mode:lines`) caps at 2,048 lines; `--range LO
    /// HI` lifts the line cap only; `--all` reveals the hidden managed
    /// surface (History/Comments sections and managed frontmatter
    /// fields), each flagged `protected`. A file over about 1 MiB still
    /// reads and carries a size note on stderr; an empty file or a
    /// whitespace-only file carries its own note. `nask read --mode
    /// markdown` returns the uncapped canonical text.
    ///
    /// This is the doc-scoped alias of the unified `read` surface: the
    /// id, stem or path resolves within the doc family, as `doc show`
    /// and every other `doc` command does, so a name a document holds is
    /// never served as another kind. The numbered read, version token,
    /// protected flags and `--all`/`--range` semantics are shared with
    /// `nask read`, which is the kind-agnostic surface and keeps the full
    /// precedence.
    Read {
        /// Doc id, file stem, or path under docs/
        id: String,
        /// Numbered line listing — the explicit spelling of the default
        /// `mode:lines` read
        #[arg(long)]
        numbered: bool,
        /// 1-based inclusive line range in full-document coordinates
        /// (e.g. `--range 1 100`); disables the 2,048-line cap only; the
        /// 2,000-character per-line cap remains; use `nask read --mode
        /// markdown` for the uncapped canonical text
        #[arg(long, num_args = 2, value_names = ["LO", "HI"])]
        range: Option<Vec<usize>>,
        /// Include hidden protected lines (managed History/Comments
        /// sections and managed frontmatter fields), each flagged
        /// `protected`
        #[arg(long)]
        all: bool,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
    },
    /// List docs, optionally filtered by type
    ///
    /// Details: `nask://guide/search`
    //
    // Stays CLI-local (see mcp ListArgs) — the `doc_type` help text
    // differs per frontend by design, and the wire's `limit`/`offset`
    // window stays wire-only.
    List {
        /// Only list docs of this type
        #[arg(long = "type")]
        doc_type: Option<String>,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
    },
    /// Search docs only (DSL query with field:value scoping, boolean
    /// operators, and markdown-structure operators).
    ///
    /// Exit codes: 0 = matches found, 1 = no matches, 2 = error
    /// (rg-style). The scoped counterpart of `search`, which searches
    /// docs and issues together.
    //
    // Stays CLI-local (see mcp SearchArgs) — `limit`/`query` help texts
    // and positional-vs-defaulted shape differ per frontend by design,
    // and the CLI scopes via the verb (`search` / `doc query` /
    // `issue query`) while the wire scopes via the `search` tool's
    // `scope` param.
    Query {
        /// Maximum number of results returned (the vault may contain
        /// more; 0 is rejected loudly)
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
        /// Show the parsed DSL structure
        #[arg(long)]
        explain: bool,
        /// Query DSL string: field:value, boolean AND/OR/NOT, parens,
        /// phrase, section:"Title", `links:[[id]]`, code:lang.
        /// Empty matches everything.
        query: String,
    },
    /// Compute the auto `## Table of Contents` of a doc (from its
    /// level-2+ headings, GFM anchors). Prints the rendered TOC block;
    /// `--json` prints the heading entries instead.
    Toc {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::DocRefParams,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
    },
    /// Context-anchored line edits (insert, replace, remove) — anchor
    /// text (unique substring of a line) or 1-based line number, never
    /// both blind: ambiguity and not-found are loud errors.
    ///
    /// These operations route through the unified protected-range-aware
    /// surface (`read`/`edit` at the top level): a line inside the
    /// managed History/Comments sections or a managed frontmatter
    /// field is rejected loudly.
    Line {
        /// The line subcommand to run.
        #[command(subcommand)]
        command: DocLineCommands,
    },
    /// Show the wikilink graph around a doc: forward links, backlinks,
    /// orphan status, and dangling links
    ///
    /// Exit codes: 0 = links found, 1 = no links (orphan) or no such
    /// doc, 2 = error.
    Links {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::DocRefParams,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
    },
    /// Soft-delete a doc (moves it to docs/.trash/)
    Delete {
        /// Doc id, file stem, or path under docs/
        id: String,
        // The token on delete is mandatory.
        /// Version token for the doc's current bytes: the delete is
        /// rejected loudly when the token does not match the current doc
        #[arg(long = "expect-version")]
        expect_version: String,
    },
    /// Edit a doc in $EDITOR; whitespace-separated arguments are supported,
    /// quoted arguments are not; VS Code-family editors wait automatically
    /// and a content change refreshes the auto fields on save
    Edit {
        /// Doc id, file stem, or path under docs/
        id: String,
    },
    /// Manage the doc's fenced code blocks (list, add, edit, remove)
    Codeblock {
        /// The codeblock subcommand to run.
        #[command(subcommand)]
        command: CodeblockCommands,
    },
    /// Manage the doc's collapsible `<details>` blocks (list, add,
    /// edit, remove)
    Details {
        /// The details subcommand to run.
        #[command(subcommand)]
        command: DocDetailsCommands,
    },
    /// Manage the doc's threaded `## Comments` section (add, list, show
    /// on the CLI; `op: update` is wire-only through the `comments` tool)
    Comment {
        /// The comment subcommand to run.
        #[command(subcommand)]
        command: DocCommentCommands,
    },
    /// Heading-path anchored section operations (read, add, move,
    /// delete)
    Section {
        /// The section subcommand to run.
        #[command(subcommand)]
        command: DocSectionCommands,
    },
    /// GFM table operations on the first table in a section (rows,
    /// insert-row, insert-column)
    Table {
        /// The table subcommand to run.
        #[command(subcommand)]
        command: DocTableCommands,
    },
    /// List-item operations on a doc (add)
    Item {
        /// The item subcommand to run.
        #[command(subcommand)]
        command: DocItemCommands,
    },
    /// Callout operations on a doc (add)
    Callout {
        /// The callout subcommand to run.
        #[command(subcommand)]
        command: DocCalloutCommands,
    },
    /// Markdown link operations on a doc (add, edit, remove, list)
    Link {
        /// The link subcommand to run.
        #[command(subcommand)]
        command: DocLinkCommands,
    },
    /// Wikilink operations on a doc (add, edit, remove, list)
    Wikilink {
        /// The wikilink subcommand to run.
        #[command(subcommand)]
        command: DocWikilinkCommands,
    },
    /// `## Related` operations on a doc (add, remove, list). Tool-written
    /// entries are validated: issue refs become `[[PREFIX-xxxx]]`
    /// wikilinks (live or closed-archived resolve; deleted rejected), doc
    /// refs become `[label](path)` links in the canonical source-relative
    /// form, and `http(s)://` urls are allowed.
    Related {
        /// The related subcommand to run.
        #[command(subcommand)]
        command: DocRelatedCommands,
    },
    /// Frontmatter `supersedes` / `superseded_by` operations on a doc
    /// (add, remove, list). ID-based and validated: the target must
    /// resolve, self-links and cycles are rejected (the error names the
    /// cycle path), and ADR chains stay monotonic.
    Supersedes {
        /// The supersedes subcommand to run.
        #[command(subcommand)]
        command: DocSupersedesCommands,
    },
    /// Frontmatter field operations (get, set, set-json, remove, list).
    ///
    /// Edits re-serialize only the frontmatter block — `serde_yaml` quotes
    /// values that need escaping, and the body is byte-identical. The
    /// `updated` field and the `## History` entry move together with
    /// content changes only, through the same write path as `doc edit`.
    Frontmatter {
        /// The frontmatter subcommand to run.
        #[command(subcommand)]
        command: DocFrontmatterCommands,
    },
    /// Research-note category operations: get, or set (which moves the
    /// file into `docs/research/<category>/`)
    Category {
        /// The category subcommand to run.
        #[command(subcommand)]
        command: DocCategoryCommands,
    },
    /// Make foreign markdown files nask docs: adds the auto fields,
    /// preserves existing frontmatter keys and the body byte-for-byte (no
    /// section backfill by default). Explicit opt-in — `nask vault
    /// doctor fix` never converts.
    ///
    /// A path inside the docs tree takes the frontmatter route. A path
    /// outside both content roots is registered in place instead: nask
    /// records it as a managed document, declares the requested `--type`
    /// (default `raw`), and leaves every byte of the file as it is. The
    /// result reports the route it took. Re-importing a registered path
    /// with a different `--type` updates the entry's declared type and
    /// leaves the file untouched.
    ///
    /// `--skeleton-only` backfills the doc type's missing required
    /// sections as bare headings — never the template's placeholder
    /// prose. `--raw` imports as the shape-free `raw` caliber instead:
    /// no required sections, title optional, no backfill (a declared
    /// type of another name is preserved verbatim as `original_type`).
    ///
    /// The overwrite path — a re-import that rewrites an existing nask
    /// doc's frontmatter — requires a `--expect-version` token for the
    /// doc's current bytes. The fresh-conversion path — a foreign file
    /// with no `type` frontmatter — needs no caller version because the
    /// freshly generated artifact IS the version.
    ///
    /// An ADR keeps the number it names, in its file name or in its `adr`
    /// field, and takes the next free number when it names none. The
    /// number is written in the frontmatter and welded into the
    /// destination name; a number another document claims, or two
    /// disagreeing claims in one source, refuse that path before anything
    /// is written while the other paths still import.
    Import {
        /// Files to make nask docs: a docs-tree path, or a vault-root-relative
        /// path outside it (which is registered in place)
        #[arg(value_name = "PATH", required = true, num_args = 1..)]
        paths: Vec<PathBuf>,
        /// Print what would change without writing
        #[arg(long)]
        dry_run: bool,
        /// Backfill the doc type's missing required sections as bare
        /// headings (skeleton-only: never template placeholder prose;
        /// off by default — the body is preserved byte-for-byte)
        #[arg(long = "skeleton-only")]
        skeleton_only: bool,
        /// Import as the shape-free `raw` caliber (no required sections;
        /// a declared type of another name is preserved as
        /// `original_type`)
        #[arg(long)]
        raw: bool,
        /// Declare the document's type (defaults to `raw` for an in-place
        /// file; a re-import of a registered path with a different type
        /// updates the entry's declared type)
        #[arg(long = "type", value_name = "TYPE")]
        doc_type: Option<String>,
        /// Version tokens for existing nask docs' current bytes
        /// (mandatory for the overwrite path — re-importing a foreign
        /// file or a no-op re-import needs no version because the
        /// artifact IS the version). The tokens are matched
        /// positionally to `paths`; if fewer versions are supplied than
        /// paths, the remaining paths get an empty token (the
        /// fresh-conversion / no-op paths accept it). A stale or empty
        /// token on an overwrite path is rejected loudly.
        #[arg(long = "expect-version", value_name = "VERSION")]
        expect_version: Vec<String>,
    },
    /// Rename a doc to a new destination and update the inbound
    /// `wikilink/markdown_link` references the move can relocate.
    ///
    /// Exactly one of `--new-stem` / `--path` is required. `--new-stem`
    /// lands a docs-tree document in its type's directory with its
    /// sub-path preserved, and a registered file in its current parent
    /// with its register key rewritten. `--path` names the destination
    /// file verbatim (vault-root-relative, ending in `.md`); a rename may
    /// not cross the content-root boundary between the register and the
    /// docs tree.
    ///
    /// An id-spelled reference is left byte-identical. A reference inside
    /// a managed `## History` or `## Comments` span is never rewritten:
    /// when the move would have invalidated it, it is left as written and
    /// the report names the file.
    ///
    /// The new stem must be a safe filename stem: lowercase ASCII alnum and
    /// hyphens only, no leading dot, no path separators. A destination
    /// equal to the document's current path is a no-op (returns the
    /// unchanged path).
    ///
    /// The multi-file operation is not atomic: the inbound references are
    /// rewritten before the rename, and a failure between the two is
    /// reported as a partial move with the completed phases and the
    /// version token to retry with. A per-file stale token on any
    /// inbound file blocks the rename before the first write, so the doc
    /// stays at its original path with its inbound files unchanged. A
    /// markdown destination that resolves to nothing before the move but
    /// would resolve to a file after it stops the rename before its first
    /// write.
    Rename {
        /// The op parameters (id, `new_stem` / `path`, version).
        #[command(flatten)]
        params: nask_core::params::DocRenameParams,
    },
    /// Stop managing a file in place: remove its register entry and leave
    /// the file exactly as it is.
    ///
    /// This is the inverse of importing an out-of-root file. The file
    /// stays where it is, byte-identical; only nask's record of it goes
    /// away. A path outside the docs tree that nask does not manage has no
    /// entry to remove.
    Unmanage {
        /// The path of the managed file (vault-root-relative, as imported)
        #[arg(value_name = "PATH")]
        path: String,
    },
    /// Repair inbound links that named a vanished path after a user-made
    /// move: `<moved-from>` is the old vault-root-relative `.md` path and
    /// `<moved-to>` the file's current path. Prints the plan before applying
    /// and supports `--dry-run` (plan only, no files written).
    RepairLinks {
        /// The vanished old path, vault-root-relative and ending in `.md`
        #[arg(long = "moved-from", value_name = "OLD")]
        moved_from: String,
        /// The path the file now occupies, vault-root-relative and ending in `.md`
        #[arg(long = "moved-to", value_name = "NEW")]
        moved_to: String,
        /// Print the plan without writing any file
        #[arg(long)]
        dry_run: bool,
    },
}

/// Research-note category operations: get the category, or set it
/// (which moves the file into `docs/research/<category>/`).
#[derive(Subcommand)]
pub enum DocCategoryCommands {
    /// Show the `category` of a research-note doc
    Get {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::DocRefParams,
    },
    /// Set the `category` of a research-note doc; moves the file into
    /// `docs/research/<category>/` (keeping the filename) and refreshes
    /// the auto fields. The inbound references the move can relocate are
    /// rewritten to the moved file's own relative destination before the
    /// move; an id-spelled reference is left byte-identical, and a
    /// reference inside a managed `## History` or `## Comments` span is
    /// never rewritten — when the move would have invalidated it, the
    /// report names the file. A markdown destination that resolves to
    /// nothing before the move but would resolve to a file after it stops
    /// the move before any write. A failure after that batch is reported
    /// as a partial move with the completed phases and the version token
    /// to retry with. Any safe category name is allowed (`projects` is the
    /// default when unset at create).
    Set {
        /// The op parameters (id, version, category).
        #[command(flatten)]
        params: nask_core::params::DocCategorySetParams,
    },
}

/// Threaded doc comments (`## Comments`): add a top-level comment or a
/// nested reply, and list the thread (an index-only, windowed listing;
/// bodies read back through `comment show`; `op: update` on the
/// `comments` tool replaces an existing comment body).
#[derive(Subcommand)]
pub enum DocCommentCommands {
    /// Append a comment (ids c1, c2, ...); --reply-to nests a reply under
    /// a top-level comment (ids c1-r1, c1-r2, ...)
    Add {
        /// The op parameters (id, version, body, `reply_to`).
        #[command(flatten)]
        params: nask_core::params::DocCommentAddParams,
    },
    /// List the doc's comment index (id, author and RFC3339 timestamp
    /// per entry; bodies read back through `comment show`)
    List {
        /// The op parameters (id, window).
        #[command(flatten)]
        params: nask_core::params::DocCommentListParams,
    },
    /// Show one comment by its id; a top-level comment prints threaded
    /// with its reply subtree
    Show {
        /// The op parameters (id, comment id).
        #[command(flatten)]
        params: nask_core::params::DocCommentShowParams,
    },
}

/// Fenced code-block subcommands on a doc: list, add, edit, remove.
#[derive(Subcommand)]
pub enum CodeblockCommands {
    /// List the doc's fenced code blocks (index, language, line range)
    List {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::DocRefParams,
    },
    /// Add a fenced code block (appends at the end; --index inserts
    /// before block n; --section adds it at the end of a section). The
    /// language is REQUIRED: MD040 requires a fenced code block to carry
    /// an info string, and this surface never guesses one (curated list,
    /// exact match): rust, python, sh, bash, yaml, json, toml, markdown,
    /// text, mermaid, katex, math, plantuml, gantt, sql, go,
    /// typescript, javascript, html, css, dockerfile, makefile
    //
    // The CLI-side lang flag stays optional past clap so the runtime
    // guard (the `codeblock_add` element op constructor, one site for
    // both frontends) can name MD040 + the curated list
    // (`doc_codeblock_add_requires_language_on_the_surface`).
    // `--section` targets a section (mutually exclusive with `--index`).
    Add {
        /// Doc id, file stem, or path under docs/
        id: String,
        // The append-mode class is token-optional; the index-addressed
        // form stays mandatory.
        /// Expect-version token for the doc's current bytes. Optional for
        /// this operation: without a token the write proceeds safely on its
        /// own; if you supply one it is still enforced, so a stale token is
        /// rejected loudly. The index-addressed form (`--index`) requires
        /// the token: omitting it there is the typed `precondition_required`
        /// rejection.
        #[arg(long = "expect-version")]
        expect_version: Option<String>,
        /// Insert before block n (1-based); default appends at the end.
        /// Mutually exclusive with `--section`.
        #[arg(long, conflicts_with = "section")]
        index: Option<usize>,
        /// Block language — the requirement is enforced by the MD040
        /// element guard after parsing; the curated value list is
        /// validated at parse time
        #[arg(
            long,
            value_parser = PossibleValuesParser::new(CODEBLOCK_LANGS.iter().copied()),
            hide_possible_values = true
        )]
        lang: Option<String>,
        /// Root-anchored section path to add the block at the end of
        /// (heading titles, `/`-separated; a `/` inside a title is
        /// doubled). Mutually exclusive with `--index`.
        #[arg(long, value_name = "PATH", conflicts_with = "index")]
        section: Option<String>,
        /// Block content, or `-` to read it from stdin
        #[arg(long)]
        content: String,
    },
    /// Replace the language and/or content of block n
    Edit {
        /// The op parameters (id, version, index, lang, content).
        #[command(flatten)]
        params: nask_core::params::DocCodeBlockEditParams,
    },
    /// Remove block n entirely (including its trailing blank line)
    Remove {
        /// The op parameters (id, version, index).
        #[command(flatten)]
        params: nask_core::params::DocCodeBlockRemoveParams,
    },
}

/// Collapsible `<details>`-block subcommands on a doc: list, add, edit,
/// remove. Blocks are the GFM-compatible `<details>` / `<summary>` /
/// `</details>` HTML form, collapsed by default in GitHub/GitLab/Obsidian
/// renderers. Indices address top-level blocks only (nested details are
/// content of their outer block).
#[derive(Subcommand)]
pub enum DocDetailsCommands {
    /// List the doc's top-level details blocks (index, summary text,
    /// line range; `(open)` marks an unterminated block)
    List {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::DocRefParams,
    },
    /// Add a details block (appends at the end; --index inserts before
    /// block n). The summary is mandatory and single-line; the content
    /// may be empty. Content with a line that would close the block is
    /// rejected.
    Add {
        /// The op parameters (id, version, index, summary, content).
        #[command(flatten)]
        params: nask_core::params::DocDetailsAddParams,
    },
    /// Replace the summary and/or content of block n. An empty summary
    /// removes the block's summary; identical summary+content is a
    /// no-op.
    Edit {
        /// The op parameters (id, version, index, summary, content).
        #[command(flatten)]
        params: nask_core::params::DocDetailsEditParams,
    },
    /// Remove block n entirely (including its trailing blank line)
    Remove {
        /// The op parameters (id, version, index).
        #[command(flatten)]
        params: nask_core::params::DocDetailsRemoveParams,
    },
}

/// Heading-path anchored section subcommands on a doc: read, add, move,
/// delete.
///
/// Paths are heading-path segments — each segment is a heading title,
/// matched exactly, first match wins (the `section_by_path` semantics).
/// A section's range includes its children.
#[derive(Subcommand)]
pub enum DocSectionCommands {
    /// Print the section (heading + content, children included)
    Read {
        /// The op parameters (id, path).
        #[command(flatten)]
        params: nask_core::params::DocSectionReadParams,
    },
    /// Add a section after the section named by the path (errors when
    /// the path matches nothing), or at the end of the document with
    /// --position end. --content must contain a heading; its level is
    /// normalized predictably: `after` derives the parent's child level
    /// (+1), and `end` matches the deepest H2+ content section (a
    /// sibling — `## Appendix` stays `## Appendix`), falling back to
    /// level 2 when none exists. The `end` section lands before the
    /// managed `## History` / `## Comments` tail, which stays last.
    // The predictable end-level rule this wording documents.
    Add {
        /// The op parameters (id, version, content, position, path).
        #[command(flatten)]
        params: nask_core::params::DocSectionAddParams,
    },
    /// Move a section (with all its children) after another section.
    /// Moving a section after itself is a no-op.
    Move {
        /// The op parameters (id, version, from, to).
        #[command(flatten)]
        params: nask_core::params::DocSectionMoveParams,
    },
    /// Delete a section (heading + content, children included)
    Delete {
        /// The op parameters (id, version, path).
        #[command(flatten)]
        params: nask_core::params::DocSectionDeleteParams,
    },
}

/// GFM table subcommands on a doc's first table in a section: rows,
/// insert-row, insert-column. Inserts re-render the whole table with
/// every cell padded to the widest cell of its column by display width
/// (CJK/emoji count double).
#[derive(Subcommand)]
pub enum DocTableCommands {
    /// Print the first table in the section (header + data rows,
    /// display-width aligned)
    Rows {
        /// The op parameters (id, path).
        #[command(flatten)]
        params: nask_core::params::DocTableRowsParams,
    },
    /// Append a row to the first table in the section and re-align all
    /// columns. A row identical to the current last row is a no-op.
    InsertRow {
        /// The op parameters (id, version, --row cells, path).
        #[command(flatten)]
        params: nask_core::params::DocTableInsertRowParams,
    },
    /// Append a column to the first table in the section and re-align
    /// all rows. A column whose header already exists is a no-op.
    InsertColumn {
        /// The op parameters (id, version, header, --value cells, path).
        #[command(flatten)]
        params: nask_core::params::DocTableInsertColumnParams,
    },
}

/// List-item subcommands on a doc: add (append to the last list of a
/// section, or start a new list).
#[derive(Subcommand)]
pub enum DocItemCommands {
    /// Append `{bullet} {item}` to the last list in the section, or
    /// start a new list when the section has none
    Add {
        /// The op parameters (id, version, item, bullet, path).
        #[command(flatten)]
        params: nask_core::params::DocItemAddParams,
    },
}

/// Callout subcommands on a doc: add (append a `> [!KIND]` callout at
/// the end of a section).
#[derive(Subcommand)]
pub enum DocCalloutCommands {
    /// Append a `> [!KIND]` callout (NOTE, TIP, WARNING, DANGER) at the
    /// end of the section
    Add {
        /// The op parameters (id, version, kind, text, path).
        #[command(flatten)]
        params: nask_core::params::DocCalloutAddParams,
    },
}

/// Markdown link subcommands on a doc: add, edit, remove, list. Link
/// targets are validated: an `http(s)://` URL or a path that resolves
/// to an existing doc or issue — vault-root-relative (`docs/...`) or
/// source-relative (`./`, `../`); the write persists the canonical
/// source-relative form; self-links are rejected. The per-op parameter
/// structs are the single-source definitions in [`nask_core::params`],
/// flattened here.
#[derive(Subcommand)]
pub enum DocLinkCommands {
    /// Add a `[label](uri)` link at the end of the section, or into the
    /// `## Related` section with --related (created at the end of the
    /// doc when missing)
    Add {
        /// The op parameters (id, version, label, uri, related, path).
        #[command(flatten)]
        params: nask_core::params::DocLinkAddParams,
    },
    /// Replace the label and/or uri of link n (1-based within the
    /// section); changed fields are validated like `add`
    Edit {
        /// The op parameters (id, version, index, label, uri, path).
        #[command(flatten)]
        params: nask_core::params::DocLinkEditParams,
    },
    /// Remove link n (1-based within the section); a line left blank by
    /// the removal is dropped
    Remove {
        /// The op parameters (id, version, index, path).
        #[command(flatten)]
        params: nask_core::params::DocLinkRemoveParams,
    },
    /// List the section's links (index, label, uri)
    List {
        /// The op parameters (id, path).
        #[command(flatten)]
        params: nask_core::params::DocLinkListParams,
    },
}

/// Wikilink subcommands on a doc: add, edit, remove, list. Targets must
/// resolve in the vault (exact path or stem match, like the graph);
/// self-links are rejected.
#[derive(Subcommand)]
pub enum DocWikilinkCommands {
    /// Add a `[[target]]` / `[[target|alias]]` link at the end of the
    /// section
    Add {
        /// The op parameters (id, version, target, alias, path).
        #[command(flatten)]
        params: nask_core::params::DocWikilinkAddParams,
    },
    /// Replace the target and/or alias of wikilink n (1-based within
    /// the section); --alias "" clears the alias
    Edit {
        /// The op parameters (id, version, index, target, alias, path).
        #[command(flatten)]
        params: nask_core::params::DocWikilinkEditParams,
    },
    /// Remove wikilink n (1-based within the section); a line left
    /// blank by the removal is dropped
    Remove {
        /// The op parameters (id, version, index, path).
        #[command(flatten)]
        params: nask_core::params::DocWikilinkRemoveParams,
    },
    /// List the section's wikilinks (index, target, alias)
    List {
        /// The op parameters (id, path).
        #[command(flatten)]
        params: nask_core::params::DocWikilinkListParams,
    },
}

/// `## Related` subcommands on a doc: add, remove, list. The add target
/// is exactly one of `--issue` (a `[[PREFIX-xxxx]]` wikilink), `--doc`
/// (a `docs/...` path link, written in the canonical source-relative
/// form), or `--uri` (an `http(s)://` url). `--label` sets the link
/// label (the wikilink alias for `--issue`); for `--doc` it defaults to
/// the target doc's title and for `--uri` to the uri itself.
#[derive(Subcommand)]
pub enum DocRelatedCommands {
    /// Add a `## Related` entry (the section is created before
    /// `## History`/`## Comments` when missing)
    Add {
        /// The op parameters (id, version, issue/doc/uri target, label).
        #[command(flatten)]
        params: nask_core::params::DocRelatedAddParams,
    },
    /// Remove every `## Related` entry of the given kind matching the
    /// target (a no-op when nothing matches)
    Remove {
        /// The op parameters (id, version, issue/doc/uri target).
        #[command(flatten)]
        params: nask_core::params::DocRelatedRemoveParams,
    },
    /// List the `## Related` entries (index, kind, label, target)
    List {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::DocRefParams,
    },
}

/// Frontmatter `supersedes` / `superseded_by` subcommands on a doc:
/// add, remove, list. Edges are ID-based and bidirectional: `add` puts
/// the target into the source's `supersedes` and the source into the
/// target's `superseded_by`; `remove` undoes both sides.
#[derive(Subcommand)]
pub enum DocSupersedesCommands {
    /// Add a supersedes edge (validated: target resolves, no self-links,
    /// no cycles — the error names the cycle path — ADR chains monotonic)
    Add {
        /// The op parameters (id, version, target).
        #[command(flatten)]
        params: nask_core::params::DocSupersedesAddParams,
    },
    /// Remove a supersedes edge (a no-op when the edge is absent)
    Remove {
        /// The op parameters (id, version, target).
        #[command(flatten)]
        params: nask_core::params::DocSupersedesRemoveParams,
    },
    /// List the doc's `supersedes` and `superseded_by` ids
    List {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::DocRefParams,
    },
}

/// Frontmatter field subcommands on a doc: get, set, set-json, remove,
/// list.
///
/// `set` parses its value argument as YAML (flow scalars, lists, maps),
/// so `set tags '[a, b]'` stores a list; `--string` stores the argument
/// verbatim as a scalar string. Values that need escaping (colons,
/// `#`-leading text, quotes, newlines, leading special characters) are
/// quoted automatically by `serde_yaml` in the stored frontmatter. Every
/// edit re-validates: the result must re-parse as YAML without duplicate
/// keys, and the doc must still conform to its schema.
#[derive(Subcommand)]
pub enum DocFrontmatterCommands {
    /// Print the YAML-serialized value of one frontmatter field
    /// (nothing when the field is absent)
    Get {
        /// The op parameters (id, field).
        #[command(flatten)]
        params: nask_core::params::DocFrontmatterGetParams,
    },
    /// Set one frontmatter field. The value argument is parsed as YAML
    /// (flow scalars, lists, and maps); `--string` stores it verbatim as
    /// a scalar string. `-` reads the value from stdin. The doc is
    /// written through the canonical path (a frontmatter-only edit moves
    /// neither `updated` nor the `## History` entry); a no-op write (the
    /// field already holds the value) touches nothing.
    Set {
        /// The op parameters (id, version, field, value, --string).
        #[command(flatten)]
        params: nask_core::params::DocFrontmatterSetParams,
    },
    /// Merge a JSON object into the frontmatter: every key of the object
    /// is set, nested objects become nested YAML mappings. The JSON is
    /// converted to YAML via serde (no hand-rolled conversion), and the
    /// doc is written through the canonical path. `-` reads the JSON
    /// from stdin.
    SetJson {
        /// The op parameters (id, version, json).
        #[command(flatten)]
        params: nask_core::params::DocFrontmatterSetJsonParams,
    },
    /// Remove one frontmatter field. Reserved keys (`id`, `type`,
    /// `title`, `created`, `updated`) and fields declared by the
    /// effective schema (such as `status`) are refused with the
    /// reserved-field suggestion; custom fields stay removable, and
    /// removing an absent custom field is a no-op that touches nothing.
    Remove {
        /// The op parameters (id, version, field).
        #[command(flatten)]
        params: nask_core::params::DocFrontmatterRemoveParams,
    },
    /// Print every frontmatter field as YAML (`key: value` per line,
    /// canonical `serde_yaml` serialization)
    List {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::DocRefParams,
    },
}

/// Context-anchored line subcommands on a doc: insert, replace, remove.
///
/// The edit target is a line resolved by a unique anchor substring
/// (`--anchor`) or a 1-based line number (`--line`) — the anchor is
/// preferred (robust to line drift), the line number is an optional
/// exact address. An anchor that matches nothing or more than one line
/// is a loud error listing the candidates; a line number out of range
/// is a loud error too. When both are given they must agree on the same
/// line. Edits are byte-preserving outside the target line: only that
/// line's content changes (or the line is inserted/removed), the rest
/// of the document is untouched, and the canonical write path recomputes
/// the auto fields (`updated`) plus the
/// config-gated TOC/numbering toggles.
///
/// These operations route through the unified protected-range-aware
/// surface: a line inside the managed History/Comments sections or a
/// managed frontmatter field is rejected loudly.
#[derive(Subcommand)]
pub enum DocLineCommands {
    /// Insert line(s) after (or, with `--before`, before) the target
    /// line. The content is inserted as one or more new lines.
    Insert {
        /// The op parameters (id, version, anchor, line, content,
        /// before).
        #[command(flatten)]
        params: nask_core::params::DocLineInsertParams,
        /// Emit typed JSON (the `UnifiedEditResult` shape — the same
        /// fields the unified `edit` tool's line ops surface)
        #[arg(long)]
        json: bool,
    },
    /// Replace the target line's full content with the new content.
    Replace {
        /// The op parameters (id, version, anchor, line, content).
        #[command(flatten)]
        params: nask_core::params::DocLineReplaceParams,
        /// Emit typed JSON (the `UnifiedEditResult` shape — the same
        /// fields the unified `edit` tool's line ops surface)
        #[arg(long)]
        json: bool,
    },
    /// Remove the target line entirely.
    Remove {
        /// The op parameters (id, version, anchor, line).
        #[command(flatten)]
        params: nask_core::params::DocLineRemoveParams,
        /// Emit typed JSON (the `UnifiedEditResult` shape — the same
        /// fields the unified `edit` tool's line ops surface)
        #[arg(long)]
        json: bool,
    },
}

/// Issue subcommands: create, show, list, update, comment, subtask,
/// delete, and more.
#[derive(Subcommand)]
pub enum IssueCommands {
    /// Create an issue
    //
    // Stays CLI-local (see mcp IssueCreateArgs) — `--body-file` +
    // `--field KEY=VALUE` pairs vs the wire's `body` + JSON-value
    // `fields` map.
    Create {
        /// Issue title
        #[arg(long)]
        title: String,
        /// Read the body from a file, or `-` for stdin (never argv)
        #[arg(long = "body-file")]
        body_file: Option<String>,
        /// Build the body from a bundled issue template (Built-in
        /// templates: task, bug, feature, sub-issue, epic, chore,
        /// qa-review, security-review; served at
        /// `nask://template/issues/{name}`) or a user override in
        /// `.nask/templates/issues/`. `--template` selects the body only
        /// and is independent of `--type`: a template named after a
        /// declared type infers that type when `--type` is omitted
        /// (`--template epic` creates an `epic`); an explicit `--type`
        /// overrides the inferred type while the template still renders;
        /// a template not named after a declared type shapes only the
        /// body. Without `--template` the body is empty unless
        /// `--body-file` is given: `--type epic` alone creates a bare
        /// epic, while `--type epic --template epic` creates a filled
        /// typed body. Unknown names error loudly. Details:
        /// `nask://guide/issues`
        #[arg(long, conflicts_with = "body_file")]
        template: Option<String>,
        /// Issue type (one of the vault's `types:`; default: the type
        /// inferred from the `--template` name when that name is a
        /// declared type, else the vault default, `task`). `--type` sets
        /// the type only and does not select a template (unlike
        /// `doc create --type`, which renders the type's template): an
        /// explicit value overrides the inferred type while `--template`
        /// still renders the body, so `--type epic` alone creates a bare
        /// epic and `--type epic --template epic` creates a filled typed
        /// body. Unknown types error listing the valid types
        #[arg(long = "type")]
        issue_type: Option<String>,
        /// Parent issue id (hierarchy link); the parent must exist and
        /// must not be a leaf-type issue
        #[arg(long)]
        parent: Option<String>,
        /// Stable filename slug: overrides the auto-derived slug from
        /// the title; sanitized (lowercase, alnum + hyphens) and must
        /// be unique within the status directory.
        #[arg(long)]
        slug: Option<String>,
        /// Project name: required when `projects:` is configured in
        /// nask.yaml; must be one of the configured names.
        #[arg(long)]
        project: Option<String>,
        /// Birth-state priority (`High`, `Medium`, `Low`, or
        /// `PriorityUnassigned`; default: `PriorityUnassigned`); the
        /// issue is born with the value — no update-history entry is
        /// written.
        #[arg(long)]
        priority: Option<Priority>,
        /// Birth-state label (repeatable); the issue is born with them —
        /// no update-history entries are written. Values are trimmed,
        /// must be non-empty, and duplicates collapse.
        #[arg(long)]
        label: Vec<String>,
        /// Extra frontmatter field `KEY=VALUE` (repeatable; values parse
        /// as YAML scalars; reserved keys are rejected loudly; declared
        /// mandatory `issue_fields:` must all be present)
        #[arg(long, value_name = "KEY=VALUE")]
        field: Vec<String>,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
    },
    /// Show an issue (rendered markdown)
    Show {
        /// Issue id
        id: String,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
        /// Resolve and display git commits linked to this issue
        /// (resolved directly from the repository's history; no external
        /// git tooling required).
        #[arg(long)]
        links: bool,
    },
    /// Numbered read surface for the edit loop: the issue-scoped alias
    /// of the unified `read` surface.
    ///
    /// The issue id resolves within the issue family, as `issue show`
    /// and every other `issue` command does, so the target kind is always
    /// `LiveIssue` (or `ArchivedIssue` for a closed-archived id) and a
    /// reference that names only a document is refused by name. The
    /// numbered read, version token, protected flags and `--all`/`--range`
    /// semantics are shared with `nask read`, which is the kind-agnostic
    /// surface and keeps the full precedence. The shared limits apply:
    /// 2,048 lines by default, 2,000 characters per line, and warn-only
    /// size (over about 1 MiB) and empty/whitespace notes on stderr;
    /// `--range LO HI` lifts the line cap only, and `nask read --mode
    /// markdown` returns the uncapped canonical text.
    Read {
        /// Issue id
        id: String,
        /// 1-based inclusive line range in full-document coordinates
        /// (e.g. `--range 1 100`); disables the 2,048-line cap only; the
        /// 2,000-character per-line cap remains; use `nask read --mode
        /// markdown` for the uncapped canonical text
        #[arg(long, num_args = 2, value_names = ["LO", "HI"])]
        range: Option<Vec<usize>>,
        /// Include hidden protected lines (managed History/Comments
        /// sections and managed frontmatter fields), each flagged
        /// `protected`
        #[arg(long)]
        all: bool,
        /// Emit typed JSON (field names match the MCP `read` tool)
        #[arg(long)]
        json: bool,
    },
    /// List issues, optionally filtered and sorted
    ///
    /// Details: `nask://guide/search`
    //
    // Stays CLI-local (see mcp ListArgs) — the wire's unified `list` is
    // wider at the parameter level: `offset` (both kinds) and the doc
    // kind's `limit` are wire-only, and `--limit` here defaults to all
    // where the wire's defaults to 20.
    List {
        /// Filter/sort/limit parameters over the same core seam as the
        /// MCP `list` tool's issue arm: `--status`, `--sort` (default:
        /// severity, highest impact first), `--limit` (default: all).
        #[command(flatten)]
        params: nask_core::params::IssueListParams,
        /// Only list issues carrying this label (repeatable; matches any)
        #[arg(long)]
        label: Vec<String>,
        /// Reverse the sort order
        #[arg(long)]
        reverse: bool,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
    },
    /// List the ready issues — the derived subset with no open blockers
    /// (a `blocked_by` target that resolves live or closed-archived to a
    /// non-closed issue). Readiness is derived at read time; closed,
    /// deleted, and unresolvable targets never block.
    ///
    /// The MCP counterpart is the `list` tool's `kind: ready` arm.
    ///
    /// Details: `nask://guide/search`
    Ready {
        /// Filter/sort/limit parameters over the same core seam as
        /// `issue list`: `--status`, `--sort` (default: severity,
        /// highest impact first), `--limit` (default: all).
        #[command(flatten)]
        params: nask_core::params::IssueListParams,
        /// Only list issues carrying this label (repeatable; matches any)
        #[arg(long)]
        label: Vec<String>,
        /// Reverse the sort order
        #[arg(long)]
        reverse: bool,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
    },
    /// Search issues only (full-text + frontmatter filters)
    ///
    /// Exit codes: 0 = matches found, 1 = no matches, 2 = error
    /// (rg-style). The scoped counterpart of `search`, which searches
    /// docs and issues together.
    Query {
        /// Maximum number of results returned (the vault may contain
        /// more; 0 is rejected loudly)
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
        /// Show the parsed DSL structure
        #[arg(long)]
        explain: bool,
        /// Query DSL string: field:value, boolean AND/OR/NOT, parens,
        /// phrase, section:"Title", `links:[[id]]`, code:lang.
        /// Empty matches everything.
        query: String,
    },
    /// Update an issue (title, status, priority, labels, ...)
    #[command(after_long_help = r#"Examples:
  nask issue update <id> --status in_progress --expect-version <token>
  nask issue update <id> --close "done" --expect-version <token>
  nask issue update <id> --reopen --expect-version <token>"#)]
    //
    // Stays CLI-local (see mcp IssueUpdateArgs) — repeatable plain
    // flags + `--field KEY=VALUE` vs string-or-vec labels, tri-state
    // `Option<bool>`, and a JSON-value `fields` map.
    Update {
        /// Issue id
        id: String,
        /// Version token for the issue's current bytes (any surface that
        /// serves it works); the update is rejected with the current
        /// token when the issue has changed (mandatory — no internal
        /// fresh-version substitution).
        #[arg(long = "expect-version")]
        expect_version: String,
        /// New issue title: the filename slug is regenerated from the new
        /// title (a collision within the status directory gets a `-2`,
        /// `-3`, … suffix) and the file moves to the new slug within its
        /// status directory, clearing a `SLUG-MISMATCH` left by a
        /// hand-edited title; a slug pinned at create time (`--slug`)
        /// does not persist across a retitle
        #[arg(long)]
        title: Option<String>,
        /// New issue type (Jira's "move" pattern): the current status is
        /// re-validated against the new type's machine; a mismatch is
        /// rejected with the allowed targets
        #[arg(long = "type")]
        issue_type: Option<String>,
        /// New status (open, `in_progress`, review, `needs_changes`, fix,
        /// `re_review`, integrate, blocked, deferred, closed)
        #[arg(long)]
        status: Option<String>,
        /// Set or clear the parent issue (hierarchy link): the parent must
        /// exist (id aliases resolve to the canonical id) and must not be
        /// a leaf-type or trashed issue; the edge must not form a cycle.
        /// An empty value (`--parent ""`) clears a non-leaf issue's edge;
        /// clearing a leaf-type issue's parent is rejected (leaf types
        /// require a parent).
        #[arg(long)]
        parent: Option<String>,
        // The full-body replace on issue update.
        /// Read the replacement body from a file, or `-` for stdin
        /// (never argv) — the whole `## Description` content container
        /// is replaced: every sibling section inside it (for example
        /// `## Context` or `## Subtasks`) is destroyed, and only
        /// frontmatter, `## History`, and `## Comments` are protected;
        /// the replacement is refused unless `--allow-replace` is set
        #[arg(long = "body-file")]
        body_file: Option<String>,
        /// Confirm the wholesale replacement: `--body-file` replaces
        /// the whole `## Description` content container and destroys
        /// every sibling section inside it; without this flag the
        /// replacement is refused (a section-scoped `edit` write or a
        /// relationships op is the non-destructive alternative)
        #[arg(long = "allow-replace")]
        allow_replace: bool,
        /// New priority (`High`, `Medium`, `Low`, or `PriorityUnassigned`)
        #[arg(long)]
        priority: Option<Priority>,
        /// Add a label (repeatable)
        #[arg(long)]
        label: Vec<String>,
        /// Remove a label (repeatable)
        #[arg(long = "remove-label")]
        remove_label: Vec<String>,
        /// Close the issue with a single-line reason
        #[arg(long)]
        close: Option<String>,
        /// Reopen a closed issue
        #[arg(long)]
        reopen: bool,
        /// Bypass the close guard-rails: allow closing with unchecked
        /// `## Subtasks` items or while an open blocker exists
        #[arg(long)]
        force: bool,
        /// Extra frontmatter field `KEY=VALUE` (repeatable; values parse
        /// as YAML scalars; reserved keys are rejected loudly; declared
        /// `issue_fields:` mandatory fields must all be present after
        /// the update)
        #[arg(long, value_name = "KEY=VALUE")]
        field: Vec<String>,
    },
    /// Edit an issue in $EDITOR; whitespace-separated arguments are supported,
    /// quoted arguments are not; VS Code-family editors wait automatically
    /// and the auto fields are refreshed on save
    Edit {
        /// Issue id
        id: String,
    },
    /// Manage the issue's `## Subtasks` checklist
    Subtask {
        /// The subtask subcommand to run.
        #[command(subcommand)]
        command: SubtaskCommands,
    },
    /// Manage the issue's threaded `## Comments` section (add, list, show
    /// — the mirror of `doc comment`; `op: update` is wire-only through
    /// the `comments` tool)
    Comment {
        /// The comment subcommand to run.
        #[command(subcommand)]
        command: IssueCommentCommands,
    },
    /// Soft-delete an issue (moves it to issues/.trash/)
    Delete {
        /// Issue id
        id: String,
        // The token on delete is mandatory.
        /// Version token for the issue's current bytes: the delete is
        /// rejected loudly when the token does not match the current issue
        #[arg(long = "expect-version")]
        expect_version: String,
    },
    /// Compact closed issue files into the JSONL closed archive.
    ///
    /// Compacts every closed issue markdown file into the closed JSONL
    /// archive — the global `issues/.archive/closed.jsonl`, or the
    /// issue's own `issues/<project>/.archive/closed.jsonl` when it
    /// belongs to a project (append a full snapshot record, remove the
    /// markdown file) — the same record shape the close flow writes, so
    /// each archived issue stays restorable: reopening it materializes
    /// the markdown file back. The scope is closed-only: a named issue
    /// that is not closed is refused loudly (live issues are deleted,
    /// not archived). `--dry-run` lists what would compact without
    /// writing; a re-run over an already-archived set is a no-op. The
    /// MCP counterpart is the `issue_archive` tool.
    Archive {
        /// Issue ids to archive (default: every closed issue); a named
        /// issue that is not closed is refused loudly
        #[arg(value_name = "ID")]
        ids: Vec<String>,
        /// Archive closed issues only — the default and only supported
        /// scope; open/other statuses are refused loudly
        #[arg(long)]
        closed_only: bool,
        /// List what would compact (ids + counts) without writing
        #[arg(long)]
        dry_run: bool,
        /// Emit typed JSON (field names match the MCP `issue_archive`
        /// tool)
        #[arg(long)]
        json: bool,
    },
    /// `## Related` operations on an issue (add, remove, list) — the
    /// mirror of `doc related`: issue refs become `[[PREFIX-xxxx]]`
    /// wikilinks, doc refs `[label](path)` links in the canonical
    /// source-relative form (`docs/...` accepted as input), urls
    /// allowed.
    Related {
        /// The related subcommand to run.
        #[command(subcommand)]
        command: IssueRelatedCommands,
    },
    /// Frontmatter `supersedes` / `superseded_by` operations on an issue
    /// (add, remove, list) — ID-based, validated, acyclic.
    Supersedes {
        /// The supersedes subcommand to run.
        #[command(subcommand)]
        command: IssueSupersedesCommands,
    },
    /// Frontmatter `blocked_by` / `blocks` dependency operations on an
    /// issue (add, remove, list) — directed issue-to-issue edges, kept
    /// in sync on both sides; self-edges are rejected, other cycles are
    /// legal writes (`doctor` flags them).
    Deps {
        /// The deps subcommand to run.
        #[command(subcommand)]
        command: IssueDepsCommands,
    },
    /// List git commits linked to this issue via commit-message
    /// references (resolved directly from the repository's history; no
    /// external git tooling required).
    Links {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::IssueRefParams,
        /// Emit typed JSON (field names match the MCP tool outputs)
        #[arg(long)]
        json: bool,
    },
}

/// Threaded issue comments (`## Comments` after `## History`): add a
/// top-level comment or a nested reply, and list the thread — the mirror
/// of [`DocCommentCommands`] with the same flags and id scheme (c1, c2,
/// ...; replies c1-r1, c1-r2, ... one level deep).
#[derive(Subcommand)]
pub enum IssueCommentCommands {
    /// Append a comment (ids c1, c2, ...); --reply-to nests a reply under
    /// a top-level comment (ids c1-r1, c1-r2, ...)
    Add {
        /// The op parameters (id, version, body, `reply_to`).
        #[command(flatten)]
        params: nask_core::params::IssueCommentAddParams,
    },
    /// List the issue's comment index (id, author and RFC3339 timestamp
    /// per entry; bodies read back through `comment show`)
    List {
        /// The op parameters (id, window).
        #[command(flatten)]
        params: nask_core::params::IssueCommentListParams,
    },
    /// Show one comment by its id; a top-level comment prints threaded
    /// with its reply subtree
    Show {
        /// The op parameters (id, comment id).
        #[command(flatten)]
        params: nask_core::params::IssueCommentShowParams,
    },
}

/// `## Related` subcommands on an issue: add, remove, list (mirror of
/// [`DocRelatedCommands`] — same flags and validation).
#[derive(Subcommand)]
pub enum IssueRelatedCommands {
    /// Add a `## Related` entry (the section is created at the end of
    /// the body when missing — before `## History` on render)
    Add {
        /// The op parameters (id, version, issue/doc/uri target, label).
        #[command(flatten)]
        params: nask_core::params::IssueRelatedAddParams,
    },
    /// Remove every `## Related` entry of the given kind matching the
    /// target (a no-op when nothing matches)
    Remove {
        /// The op parameters (id, version, issue/doc/uri target).
        #[command(flatten)]
        params: nask_core::params::IssueRelatedRemoveParams,
    },
    /// List the `## Related` entries (index, kind, label, target)
    List {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::IssueRefParams,
    },
}

/// Frontmatter `supersedes` / `superseded_by` subcommands on an issue:
/// add, remove, list (mirror of [`DocSupersedesCommands`]).
#[derive(Subcommand)]
pub enum IssueSupersedesCommands {
    /// Add a supersedes edge (validated: target resolves, no self-links,
    /// no cycles — the error names the cycle path)
    Add {
        /// The op parameters (id, version, target).
        #[command(flatten)]
        params: nask_core::params::IssueSupersedesAddParams,
    },
    /// Remove a supersedes edge (a no-op when the edge is absent)
    Remove {
        /// The op parameters (id, version, target).
        #[command(flatten)]
        params: nask_core::params::IssueSupersedesRemoveParams,
    },
    /// List the issue's `supersedes` and `superseded_by` ids
    List {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::IssueRefParams,
    },
}

/// Frontmatter `blocked_by` / `blocks` dependency subcommands on an
/// issue: add, remove, list.
#[derive(Subcommand)]
pub enum IssueDepsCommands {
    /// Add a `blocked_by` edge (the target gains the inverse `blocks`
    /// edge; the target must resolve to a live or closed-archived issue;
    /// self-edges are rejected, other cycles are legal writes — `doctor`
    /// flags them)
    Add {
        /// The op parameters (id, version, target).
        #[command(flatten)]
        params: nask_core::params::IssueDepsAddParams,
    },
    /// Remove a `blocked_by` edge (a no-op when the edge is absent;
    /// the target's inverse `blocks` edge is removed too)
    Remove {
        /// The op parameters (id, version, target).
        #[command(flatten)]
        params: nask_core::params::IssueDepsRemoveParams,
    },
    /// List the issue's `blocked_by` and `blocks` ids
    List {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::IssueRefParams,
    },
}

/// `## Subtasks` checklist subcommands: list, set.
#[derive(Subcommand)]
pub enum SubtaskCommands {
    /// List the `## Subtasks` checklist (index, state, text)
    List {
        /// The op parameters (id).
        #[command(flatten)]
        params: nask_core::params::IssueRefParams,
    },
    /// Check or un-check a subtask by 1-based index
    ///
    /// Index 1 on an issue that has no `## Subtasks` checklist creates
    /// the section with one empty item; any higher index then errors
    /// with a zero count.
    //
    // Stays CLI-local (see mcp IssueSubtaskSetArgs) — tri-state
    // `--done`/`--undone` flags vs a single defaulted wire bool.
    Set {
        /// Issue id
        id: String,
        /// Version token for the issue's current bytes (mandatory — any
        /// surface that serves it works; even a no-op toggle validates
        /// the token).
        #[arg(long = "expect-version")]
        expect_version: String,
        /// 1-based subtask index within `## Subtasks` (checkbox items
        /// only); index 1 creates `## Subtasks` with an empty item when
        /// the issue has none
        index: usize,
        /// Mark the subtask done (`- [x]`; the default when neither
        /// flag is given)
        #[arg(long, conflicts_with = "undone")]
        done: bool,
        /// Un-check the subtask (`- [ ]`)
        #[arg(long)]
        undone: bool,
        /// Reason recorded in the issue History
        #[arg(long)]
        reason: Option<String>,
    },
}

/// Resource subcommands: get — the CLI counterpart of the MCP
/// `resource_get` tool, rendering the actual served resource body
/// (`nask://guide`, `nask://schema`, `nask://reference/op`,
/// `nask://reference/query-dsl`, `nask://reference/doc-types`,
/// `nask://template/docs/{name}`, `nask://template/issues/{name}`).
#[derive(Subcommand)]
pub enum ResourceCommands {
    /// Print the served body of one nask:// resource. Accepts the full
    /// URI (`nask://guide`) or a bare suffix (`guide`,
    /// `template/docs/adr`). An unknown URI is a loud error naming the
    /// valid URIs.
    Get {
        /// Resource URI, with or without the `nask://` scheme
        uri: String,
        /// Emit typed JSON (field names match the MCP `resource_get`
        /// tool's structuredContent)
        #[arg(long)]
        json: bool,
    },
}

/// Whether ANSI color may be emitted (`NO_COLOR` spec, <https://no-color.org>).
///
/// Nask emits no ANSI colors; this is the single decision point
/// all color output must go through so `NO_COLOR` keeps working
/// (any value, including empty, disables color).
#[must_use]
pub fn color_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none()
}

/// The clap command tree. The caller guard is `--expect-version`, so
/// clap's auto `-V, --version` print-version flag is live on every
/// command, mutator leaves included (`nask edit -V` prints the
/// version). Every construction site (parse, completion, help
/// snapshots, parity walks) goes through this.
#[must_use]
pub fn cli_command() -> clap::Command {
    Cli::command()
}

/// Parse `std::env::args_os()` against the CLI command tree, printing
/// and exiting on error exactly like `Parser::parse`.
#[must_use]
pub fn parse() -> Cli {
    Cli::from_arg_matches(&cli_command().get_matches_from(std::env::args_os()))
        .unwrap_or_else(|err| err.exit())
}

/// Every leaf command of the CLI, each as a path of subcommand names
/// (e.g. `["doc", "create"]`), sorted. Walks the prepared clap tree
/// (see [`cli_command`]) — the parity test's single source of truth.
#[must_use]
pub fn command_tree() -> Vec<Vec<String>> {
    fn walk(command: &clap::Command, path: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        let subcommands: Vec<clap::Command> = command.get_subcommands().cloned().collect();
        if subcommands.is_empty() {
            out.push(path.clone());
            return;
        }
        for subcommand in subcommands {
            path.push(subcommand.get_name().to_string());
            walk(&subcommand, path, out);
            path.pop();
        }
    }

    let mut out = Vec::new();
    walk(&cli_command(), &mut Vec::new(), &mut out);
    out.sort();
    out
}

/// One CLI argument as captured for the CLI↔MCP schema snapshots.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CommandArgSnapshot {
    /// Long flag form (`--title`) for options/flags; the value name for
    /// positionals (e.g. `id`).
    pub name: String,
    /// Whether clap requires the argument.
    pub required: bool,
}

/// The argument surface of one CLI leaf command: long flags (sorted) and
/// positionals (declaration order).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CommandArgSurface {
    /// Long flags, sorted by name for stable diffs.
    pub flags: Vec<CommandArgSnapshot>,
    /// Positional arguments, in declaration order.
    pub positionals: Vec<CommandArgSnapshot>,
}

/// Walk [`Cli::command()`] down `path` (e.g. `&["doc", "create"]`) and
/// capture the leaf's argument surface — the CLI side of the CLI↔MCP
/// schema snapshots. `None` when the path does not resolve to a leaf
/// command.
#[must_use]
pub fn command_arg_surface(path: &[&str]) -> Option<CommandArgSurface> {
    let mut command = cli_command();
    for name in path {
        let child = command.find_subcommand(name)?.clone();
        command = child;
    }
    let mut flags = Vec::new();
    let mut positionals = Vec::new();
    for arg in command.get_arguments() {
        let required = arg.is_required_set();
        if arg.is_positional() {
            positionals.push(CommandArgSnapshot {
                name: arg.get_id().to_string(),
                required,
            });
        } else if let Some(long) = arg.get_long() {
            flags.push(CommandArgSnapshot {
                name: format!("--{long}"),
                required,
            });
        }
    }
    flags.sort_by(|a, b| a.name.cmp(&b.name));
    Some(CommandArgSurface { flags, positionals })
}

/// Build the `clap::Command` tree with tool gating applied: disabled
/// tools are hidden from `--help` and rejected at parse time.
///
/// Uses the [`nask_api::PARITY`] table to map CLI paths to tool names.
/// CLI-only commands are always visible.
///
/// When `filter` is all-enabled (no `tools:` block in `nask.yaml`),
/// returns the unmodified command tree.
#[must_use]
pub fn filtered_command(filter: &nask_core::tool_filter::ToolFilter) -> clap::Command {
    let mut command = cli_command();

    // Walk the command tree and hide disabled subcommands.
    hide_disabled_subcommands(&mut command, &[], filter);

    command
}

/// The matched subcommand path of a parsed invocation (root first, e.g.
/// `["doc", "create"]`) — the input for both help-hiding and the
/// parse-time gating enforcement. The path comes from clap's own parse
/// result, never from argv guessing.
#[must_use]
pub fn matched_command_path(matches: &clap::ArgMatches) -> Vec<String> {
    let mut path = Vec::new();
    let mut current = matches;
    while let Some((name, subcommand)) = current.subcommand() {
        path.push(name.to_string());
        current = subcommand;
    }
    path
}

/// The tool a parsed command path is gated by, when the filter disables
/// it: the CLI-side enforcement predicate. `None` for paths without a
/// tool mapping (meta commands, parent commands, CLI-only leaves
/// outside the synthetic mapping), for enabled tools, and for the
/// always-enabled floor (the same floor MCP applies, so the transports
/// agree). The mapping reuses the same
/// `cli_path_to_tool_name` the help-hiding walk uses, so visibility and
/// enforcement can never disagree.
#[must_use]
pub fn gated_command_tool(
    path: &[String],
    filter: &nask_core::tool_filter::ToolFilter,
) -> Option<String> {
    cli_path_to_tool_name(path)
        .filter(|tool| !nask_api::gating::is_always_enabled(tool) && !filter.is_enabled(tool, None))
}

/// Recursively hide subcommands whose mapped tool is disabled.
fn hide_disabled_subcommands(
    cmd: &mut clap::Command,
    path: &[String],
    filter: &nask_core::tool_filter::ToolFilter,
) {
    let subcommand_names: Vec<String> = cmd
        .get_subcommands()
        .map(|sc| sc.get_name().to_string())
        .collect();

    for name in subcommand_names {
        let mut child_path: Vec<String> = path.to_vec();
        child_path.push(name.clone());

        // Map the CLI path to a tool name via PARITY or CLI_ONLY mapping.
        let tool_name = cli_path_to_tool_name(&child_path);

        // If there's a tool mapping and it's disabled, hide the subcommand.
        // The always-enabled floor is never hidden — MCP keeps
        // serving those tools, so the CLI keeps them visible and runnable.
        if let Some(ref tool) = tool_name
            && !nask_api::gating::is_always_enabled(tool)
            && !filter.is_enabled(tool, None)
        {
            // Hide this subcommand.
            if let Some(sub) = cmd.get_subcommands_mut().find(|sc| sc.get_name() == name) {
                *sub = std::mem::take(sub).hide(true);
            }
            continue; // Don't recurse into hidden subcommands.
        }

        // Recurse into visible subcommands.
        // We need to get a mutable reference to the subcommand.
        // Since `get_subcommands_mut()` borrows `cmd` mutably, we collect
        // the child first.
        let mut child = cmd
            .get_subcommands()
            .find(|sc| sc.get_name() == name)
            .cloned()
            .unwrap_or_default();

        hide_disabled_subcommands(&mut child, &child_path, filter);

        // Replace the subcommand with the modified version.
        // clap doesn't have a direct replace method; we use the mutable
        // iterator approach.
        if let Some(sub) = cmd.get_subcommands_mut().find(|sc| sc.get_name() == name) {
            *sub = child;
        }
    }
}

/// `CLI_ONLY` paths that are destructive and have a synthesized tool name
/// for gating purposes. These paths don't have MCP counterparts but are
/// still subject to tool gating (e.g., `doc delete` under `preset: safe`).
const CLI_ONLY_TOOL_NAMES: &[(&[&str], &str)] = &[
    // The doc-scoped alias of the unified `read` tool — gated by the same
    // tool name as the top-level `nask read`.
    (&["doc", "read"], "read"),
    // The issue-scoped alias of the unified `read` tool — gated by the
    // same tool name.
    (&["issue", "read"], "read"),
    (&["doc", "delete"], "doc_delete"),
    (&["doc", "edit"], "doc_edit"),
    (&["issue", "delete"], "issue_delete"),
    (&["issue", "edit"], "issue_edit"),
    (&["vault", "doctor"], "doctor"),
    // `config unset` routes through the `config_set` tool (its `unset`
    // op), so denying `config_set` must hide and reject it on the CLI
    // too — the enforcement predicate maps through this same table.
    (&["config", "unset"], "config_set"),
];

/// Map a CLI command path to a tool name via the PARITY table,
/// falling back to `CLI_ONLY` tool name mapping for destructive
/// commands that don't have MCP counterparts.
/// Returns `None` for paths that are purely CLI-only (meta commands
/// like `mcp`, `completion`, read-only diagnostics like `query`, `lint`).
#[must_use]
fn cli_path_to_tool_name(path: &[String]) -> Option<String> {
    // Try PARITY first (1:1 mapped tools).
    if let Some(tool_name) = nask_api::PARITY
        .iter()
        .find(|(cli_path, _)| {
            cli_path.len() == path.len()
                && cli_path.iter().zip(path.iter()).all(|(a, b)| **a == **b)
        })
        .map(|(_, tool_name)| (*tool_name).to_string())
    {
        return Some(tool_name);
    }

    // Fall back to CLI_ONLY synthetic tool names for destructive commands.
    CLI_ONLY_TOOL_NAMES
        .iter()
        .find(|(cli_path, _)| {
            cli_path.len() == path.len()
                && cli_path.iter().zip(path.iter()).all(|(a, b)| **a == **b)
        })
        .map(|(_, tool_name)| (*tool_name).to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)] // tests unwrap freely
    use super::cli_command;
    use super::color_enabled;
    use nask_core::tool_filter::{ToolAnnotation, ToolFilter, ToolGatingConfig};

    fn gating_tools() -> Vec<ToolAnnotation> {
        vec![
            ToolAnnotation {
                name: "read".into(),
                destructive: false,
            },
            ToolAnnotation {
                name: "edit".into(),
                destructive: true,
            },
            ToolAnnotation {
                name: "doc_read".into(),
                destructive: false,
            },
            ToolAnnotation {
                name: "doc_delete".into(),
                destructive: true,
            },
        ]
    }

    #[test]
    fn no_color_env_disables_color() {
        // Scoped env mutation (`temp-env`): NO_COLOR snaps back on
        // scope exit, so no process state leaks to other tests.
        temp_env::with_var_unset("NO_COLOR", || {
            assert!(color_enabled(), "color on when NO_COLOR is unset");
        });
        temp_env::with_var("NO_COLOR", Some(""), || {
            assert!(!color_enabled(), "NO_COLOR (even empty) disables color");
        });
    }

    #[test]
    fn read_only_gating_hides_unified_edit_and_doc_read_aliases() {
        // Deny the unified `edit` tool: both the top-level `nask edit`
        // and the doc-scoped `nask doc read` → `read` alias should be
        // hidden from the filtered CLI tree.
        let filter = ToolFilter::new(
            ToolGatingConfig {
                deny: Some(vec!["edit".into()]),
                ..Default::default()
            },
            &gating_tools(),
        )
        .expect("filter");
        let cmd = super::filtered_command(&filter);
        let edit = cmd
            .find_subcommand("edit")
            .expect("edit exists in the tree");
        assert!(
            edit.is_hide_set(),
            "`edit` must be hidden when the edit tool is denied"
        );
        let read = cmd
            .find_subcommand("read")
            .expect("read exists in the tree");
        assert!(
            !read.is_hide_set(),
            "top-level read stays visible (read tool enabled)"
        );
        let doc = cmd.find_subcommand("doc").expect("doc remains");
        let doc_read = doc.find_subcommand("read").expect("doc read exists");
        assert!(
            !doc_read.is_hide_set(),
            "doc read stays visible (read tool enabled)"
        );
        let issue = cmd.find_subcommand("issue").expect("issue remains");
        let issue_read = issue.find_subcommand("read").expect("issue read exists");
        assert!(
            !issue_read.is_hide_set(),
            "issue read alias hidden when read tool denied"
        );
    }

    #[test]
    fn cli_tree_builds_clean_under_debug_assertions() {
        // clap's debug_asserts.rs is compiled into debug builds;
        // the tree must stay internally consistent (no duplicate arg ids).
        let mut cmd = cli_command();
        cmd.build();
    }

    #[test]
    fn mutator_leaves_keep_the_auto_version_flag_and_the_expect_version_token() {
        // The caller guard is `--expect-version`, so the auto
        // print-version flag is live on the mutator leaf (`nask edit -V`
        // prints the version) and the token arg is the sole
        // `--expect-version` owner.
        let mut cmd = cli_command();
        cmd.build();
        let edit = cmd.find_subcommand("edit").expect("edit in tree");
        let version_flag = edit
            .get_arguments()
            .filter(|a| a.get_long() == Some("version"))
            .count();
        assert_eq!(
            version_flag, 1,
            "edit carries exactly one `--version` (the auto print-version flag)"
        );
        let expect_args: Vec<_> = edit
            .get_arguments()
            .filter(|a| a.get_long() == Some("expect-version"))
            .collect();
        assert_eq!(
            expect_args.len(),
            1,
            "edit must expose exactly one `--expect-version` (the caller guard)"
        );
        assert!(
            expect_args
                .iter()
                .any(|a| !matches!(a.get_action(), clap::ArgAction::Version)),
            "the sole `--expect-version` on edit must be the value token"
        );
        let root_version_flags = cmd
            .get_arguments()
            .filter(|a| {
                a.get_long() == Some("version")
                    && matches!(a.get_action(), clap::ArgAction::Version)
            })
            .count();
        assert_eq!(root_version_flags, 1, "root keeps `nask --version`");
    }

    #[test]
    fn read_only_gating_hides_issue_read_alias_when_read_is_denied() {
        // Deny the unified `read` tool: the issue-scoped `nask issue
        // read` alias (which routes through the same `read` tool name)
        // must be hidden too.
        let filter = ToolFilter::new(
            ToolGatingConfig {
                deny: Some(vec!["read".into()]),
                ..Default::default()
            },
            &gating_tools(),
        )
        .expect("filter");
        let cmd = super::filtered_command(&filter);
        let read = cmd
            .find_subcommand("read")
            .expect("read exists in the tree");
        assert!(
            read.is_hide_set(),
            "top-level read hidden when read tool denied"
        );
        let issue = cmd.find_subcommand("issue").expect("issue remains");
        let issue_read = issue.find_subcommand("read").expect("issue read exists");
        assert!(
            issue_read.is_hide_set(),
            "issue read alias hidden when read tool denied"
        );
        let doc = cmd.find_subcommand("doc").expect("doc remains");
        let doc_read = doc.find_subcommand("read").expect("doc read exists");
        assert!(
            doc_read.is_hide_set(),
            "doc read alias hidden when read tool denied"
        );
    }

    /// The full shipped gating annotation table (the unit tests above use
    /// a trimmed fixture; enforcement parity with MCP needs every name).
    fn real_gating_tools() -> Vec<ToolAnnotation> {
        nask_api::TOOL_ANNOTATIONS
            .iter()
            .map(|(name, destructive)| ToolAnnotation {
                name: (*name).to_string(),
                destructive: *destructive,
            })
            .collect()
    }

    #[test]
    fn matched_command_path_walks_the_parsed_subcommand_tree() {
        // Enforcement reads the parsed path, never argv guessing —
        // nested leaves and single leaves both resolve.
        let matches = cli_command()
            .try_get_matches_from(["nask", "doc", "create", "--type", "doc", "--title", "T"])
            .expect("doc create parses");
        assert_eq!(
            super::matched_command_path(&matches),
            vec!["doc".to_string(), "create".to_string()]
        );

        // The umbrella places the info/index leaves under `vault`; the
        // parsed path is the three-segment form.
        let matches = cli_command()
            .try_get_matches_from(["nask", "vault", "info"])
            .expect("vault info parses");
        assert_eq!(
            super::matched_command_path(&matches),
            vec!["vault".to_string(), "info".to_string()]
        );

        let matches = cli_command()
            .try_get_matches_from(["nask", "vault", "index", "rebuild"])
            .expect("vault index rebuild parses");
        assert_eq!(
            super::matched_command_path(&matches),
            vec![
                "vault".to_string(),
                "index".to_string(),
                "rebuild".to_string()
            ]
        );
    }

    #[test]
    fn gated_command_tool_flags_disabled_leaves_and_respects_the_floor() {
        // The CLI enforcement predicate maps the parsed path to its tool
        // and reports it only when the filter disables it.
        let filter = ToolFilter::new(
            ToolGatingConfig {
                deny: Some(vec!["read".into(), "doc_create".into(), "validate".into()]),
                ..Default::default()
            },
            &real_gating_tools(),
        )
        .expect("filter");

        assert_eq!(
            super::gated_command_tool(&["read".to_string()], &filter).as_deref(),
            Some("read"),
            "a denied top-level leaf is enforced"
        );
        assert_eq!(
            super::gated_command_tool(&["doc".to_string(), "create".to_string()], &filter)
                .as_deref(),
            Some("doc_create"),
            "a denied nested leaf is enforced"
        );
        assert_eq!(
            super::gated_command_tool(&["vault".to_string(), "overview".to_string()], &filter),
            None,
            "unmapped/meta paths are never gated"
        );
        assert_eq!(
            super::gated_command_tool(&["doc".to_string()], &filter),
            None,
            "parent paths are never gated"
        );
        // The always-enabled floor survives a deny: MCP keeps
        // serving `validate`, so the CLI must keep running it too.
        assert_eq!(
            super::gated_command_tool(&["vault".to_string(), "validate".to_string()], &filter),
            None,
            "the always-enabled floor is never enforced"
        );

        // Hiding agrees with enforcement: the floored command stays
        // visible even when denied.
        let cmd = super::filtered_command(&filter);
        let vault = cmd.find_subcommand("vault").expect("vault remains");
        let validate = vault
            .find_subcommand("validate")
            .expect("vault validate exists in the tree");
        assert!(
            !validate.is_hide_set(),
            "the always-enabled floor stays visible under a deny"
        );
    }
}
