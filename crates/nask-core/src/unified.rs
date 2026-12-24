// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! The unified read/edit surface.
//!
//! One front for doc, issue, archived, and plain Markdown targets: a
//! unified `read` returning the numbered surface with its version token
//! and target identity, and a unified `edit` applying a versioned batch
//! through the protected-range machinery. Domain-specific operations
//! (comments, history, query, graph, links, subtasks,
//! related/supersedes/deps, create/import) stay dedicated tools; the generic
//! edit surface coexists with them and knows what it must not touch
//! (managed sections and managed frontmatter fields are protected, and
//! edits into them are loud errors).
//!
//! This is also the home of the wrapped legacy line seam: the old
//! `doc line` insert/replace/remove syntax (anchor substring / 1-based
//! line number) is converted into protected-range-aware edit operations
//! here — the legacy seam bypassed the
//! managed-content protection that the versioned batch enforces.

use std::fmt::Write as _;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::edit_batch::{
    EditBatch, EditBatchError, EditKind, EditOperation, EditTarget, OpVerdict, Snapshot,
    SnapshotError, apply_batch_to_target, classify_batch,
};
use crate::element_ops::ElementOp;
use crate::line_edit::LineEditError;
use crate::target::{Target, TargetError, TargetKind};

/// One deterministic re-parse/lint finding returned after a tolerant
/// apply (HEJ-Robust contract, arXiv:2605.02215): similarity metrics
/// stay stable while functional correctness collapses, so a fuzzy apply
/// must return structural findings, not just a confidence score.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct VerifyFinding {
    /// The rule that fired (an `MD0xx` markdownlint id or a nask-native
    /// rule name).
    pub rule: String,
    /// `error` or `warning`.
    pub severity: &'static str,
    /// 1-based line; `0` when the finding covers the whole document.
    pub line: usize,
    /// 1-based column; `0` when the finding covers the whole line.
    pub column: usize,
    /// What is wrong.
    pub message: String,
}

impl VerifyFinding {
    /// Build a [`VerifyFinding`] from a lint [`crate::lint::Finding`].
    #[must_use]
    pub fn from_finding(finding: &crate::lint::Finding) -> Self {
        Self {
            rule: finding.rule.clone(),
            severity: match finding.severity {
                crate::lint::Severity::Error => "error",
                crate::lint::Severity::Warning => "warning",
            },
            line: finding.line,
            column: finding.column,
            message: finding.message.clone(),
        }
    }
}

/// Options for a unified read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnifiedReadOptions {
    /// 1-based inclusive line range in full-document coordinates
    /// (`[lo, hi]`); disables the 2,048-line default cap.
    pub range: Option<(usize, usize)>,
    /// Include hidden managed lines (History/Comments sections and
    /// managed frontmatter fields), each flagged `protected`.
    pub all: bool,
}

/// The unified read surface: the numbered read of any target, decorated
/// with the target kind and identity. The payload LEADS with the
/// canonical section map: structure first, body after —
/// the map is the navigation contract every read consumer shares
/// (section paths, levels, line ranges, protected markers, and each
/// section's link inventory), emitted before any body slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct UnifiedRead {
    /// The canonical section map: every heading section in document
    /// order with its root-anchored path, level, full-document line
    /// range, protected marker, and per-section link inventory.
    pub map: Vec<SectionMapEntry>,
    /// The backend read surface (the `Snapshot::numbered_read` shape).
    #[serde(flatten)]
    pub read: crate::edit_batch::NumberedRead,
    /// The target kind that was read.
    pub target: TargetKind,
}

/// One entry of the canonical section map: a structural
/// Markdown heading section with the metadata an edit loop needs to
/// navigate and target edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct SectionMapEntry {
    /// Root-anchored heading path (each segment a heading title,
    /// matched exactly — the edit ops' section selector vocabulary).
    pub path: Vec<String>,
    /// Markdown heading level (1 = `#`).
    pub level: u8,
    /// 1-based first line of the section (the heading line).
    pub start_line: usize,
    /// 1-based last line covered by the section (before the next
    /// same-or-higher heading or EOF).
    pub end_line: usize,
    /// Whether the section intersects a managed protected range
    /// (History/Comments and managed frontmatter) — edits inside are
    /// rejected by the edit surface. Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
    /// The section's link inventory: every `[[wikilink]]` target and
    /// internal `[label](uri)` target referenced by the section, sorted
    /// and deduplicated. External URLs (http/https) are not vault
    /// references and never appear. Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
}

/// The numbered-read surface is directly accessible on a [`UnifiedRead`]
/// (`read.version`, `read.lines`, ...) — the flattened JSON shape has a
/// flattened Rust shape too.
impl std::ops::Deref for UnifiedRead {
    type Target = crate::edit_batch::NumberedRead;

    fn deref(&self) -> &Self::Target {
        &self.read
    }
}

/// Errors from a unified read.
#[derive(Debug, Error)]
pub enum UnifiedReadError {
    /// The target reference could not be resolved.
    #[error(transparent)]
    Resolve(#[from] TargetError),
    /// The snapshot could not be built from the target.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
    /// The numbered read rejected the options.
    #[error(transparent)]
    Read(#[from] crate::edit_batch::NumberedReadError),
}

/// The mutation kind of a unified edit operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub enum UnifiedEditKind {
    /// Insert payload at a zero-width line or section/byte position.
    Insert,
    /// Replace the selected range while preserving line-range
    /// termination: a replaced line keeps its trailing newline, so the
    /// following lines do not shift. A payload that would merge a
    /// following heading into its last line (a section or byte range
    /// whose trailing separator is not re-supplied) is refused as a
    /// structural error naming the separator contract.
    Update,
    /// Replace the selected range with the payload exactly as supplied:
    /// the payload's own trailing-newline structure decides the
    /// separation, so a payload without the range's trailing newline
    /// drops it (the payload's last line joins the following line) and
    /// the line numbers after the range may shift. A resulting
    /// line-structure change carries a loud advisory naming the class
    /// and the real shift — unless the merge would demote a following
    /// heading, which is refused as a structural error instead.
    Replace,
    /// Delete the selected range.
    Delete,
}

/// One operation of a unified edit, expressed in snapshot coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifiedEditOp {
    /// The kind of mutation.
    pub kind: UnifiedEditKind,
    /// Replacement or insertion payload (ignored by delete).
    pub text: String,
    /// 1-based inclusive line range (`[lo, hi]`) addressing lines in the
    /// snapshot — `Update`/`Delete` select the range, `Insert` uses
    /// `lo == hi` as the insertion cursor (`line_count + 1` addresses
    /// EOF). Mutually exclusive with `section`.
    pub range: Option<(usize, usize)>,
    /// Root-anchored section path selector (heading titles, matched
    /// exactly, first match wins). Mutually exclusive with `range`.
    pub section: Option<Vec<String>>,
}

impl From<crate::element_ops::ElementOp> for UnifiedEditKind {
    fn from(op: crate::element_ops::ElementOp) -> Self {
        Self::from(op.edit_kind())
    }
}

impl UnifiedEditOp {
    /// Construct an update operation over a 1-based inclusive line range.
    #[must_use]
    pub fn update_lines(lo: usize, hi: usize, text: impl Into<String>) -> Self {
        Self {
            kind: UnifiedEditKind::Update,
            text: text.into(),
            range: Some((lo, hi)),
            section: None,
        }
    }

    /// Construct an insert operation at a line cursor.
    #[must_use]
    pub fn insert_at(line: usize, text: impl Into<String>) -> Self {
        Self {
            kind: UnifiedEditKind::Insert,
            text: text.into(),
            range: Some((line, line)),
            section: None,
        }
    }

    /// Construct a delete operation over a 1-based inclusive line range.
    #[must_use]
    pub const fn delete_lines(lo: usize, hi: usize) -> Self {
        Self {
            kind: UnifiedEditKind::Delete,
            text: String::new(),
            range: Some((lo, hi)),
            section: None,
        }
    }

    /// Construct an update operation over a root-anchored section path.
    #[must_use]
    pub fn section(path: Vec<String>, text: impl Into<String>) -> Self {
        Self {
            kind: UnifiedEditKind::Update,
            text: text.into(),
            range: None,
            section: Some(path),
        }
    }

    /// Convert this operation into the backend batch representation,
    /// validating the target-selection invariants. A shape failure is
    /// reported per operation through the batch rejection,
    /// never as a whole-batch opaque error.
    fn to_edit_operation(&self) -> Result<EditOperation, OpShapeFailure> {
        if self.range.is_some() && self.section.is_some() {
            return Err(OpShapeFailure {
                reason: "an operation cannot carry both a line range and a section path"
                    .to_string(),
                suggestion: "send either a 1-based line range or a section path, not both"
                    .to_string(),
            });
        }
        // The guard above already rejects range-and-section together; the
        // match is exhaustive by construction (both Some is unreachable).
        let target = match (&self.range, &self.section) {
            (Some((lo, hi)), None) => EditTarget::Lines {
                start: *lo,
                end: *hi,
            },
            (None, Some(path)) => {
                if path.is_empty() {
                    return Err(OpShapeFailure {
                        reason: "an operation needs a line range or a section path".to_string(),
                        suggestion: "name at least the root heading in the section path"
                            .to_string(),
                    });
                }
                EditTarget::Section { path: path.clone() }
            }
            (None, None) => {
                return Err(OpShapeFailure {
                    reason: "an operation needs a line range or a section path".to_string(),
                    suggestion: "add a 1-based line range or a section path".to_string(),
                });
            }
            (Some(_), Some(_)) => {
                // Guarded above; unreachable but kept exhaustive.
                return Err(OpShapeFailure {
                    reason: "an operation cannot carry both a line range and a section path"
                        .to_string(),
                    suggestion: "send either a 1-based line range or a section path, not both"
                        .to_string(),
                });
            }
        };
        Ok(EditOperation {
            kind: self.kind.into(),
            target,
            text: self.text.clone(),
        })
    }
}

impl From<EditKind> for UnifiedEditKind {
    fn from(kind: EditKind) -> Self {
        match kind {
            EditKind::Insert => Self::Insert,
            EditKind::Update => Self::Update,
            EditKind::Replace => Self::Replace,
            EditKind::Delete => Self::Delete,
        }
    }
}

impl From<UnifiedEditKind> for EditKind {
    fn from(kind: UnifiedEditKind) -> Self {
        match kind {
            UnifiedEditKind::Insert => Self::Insert,
            UnifiedEditKind::Update => Self::Update,
            UnifiedEditKind::Replace => Self::Replace,
            UnifiedEditKind::Delete => Self::Delete,
        }
    }
}

/// One operation-shape failure of a unified op (contradictory or
/// missing selectors): the two halves of a verdict failure.
struct OpShapeFailure {
    reason: String,
    suggestion: String,
}

/// A complete unified edit request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifiedEditRequest {
    /// The target reference (doc id/stem/path, issue id, archived id,
    /// or plain path), resolved exactly like `read`.
    pub target: String,
    /// The caller's expect-version token for the target's current
    /// bytes. Coordinate splices are a MANDATORY class: an
    /// empty token is the typed `precondition_required` outcome, never
    /// a transport error.
    pub version: String,
    /// The operations, in document order, in snapshot coordinates.
    pub operations: Vec<UnifiedEditOp>,
    /// Validate and report without writing anything. A changed batch
    /// runs the same target-kind finalisation and artifact gate as an
    /// apply, so its text and delta warnings are the artifact a write
    /// would persist; the reported version stays the pre-edit snapshot
    /// token.
    pub dry_run: bool,
    /// Response text policy: `false` (the wire default) omits the full
    /// document from the result — the version token and per-op verdicts
    /// suffice, and the agent re-reads on demand; `true` echoes the
    /// resulting document (the CLI human rendering passes `true`, while
    /// CLI `--json` opts in with `--include-text`).
    pub include_text: bool,
}

/// The result of a unified edit. Default-valued fields are omitted on
/// the wire; absence means the documented default.
#[derive(Debug, Clone, PartialEq, schemars::JsonSchema)]
// The bools are independent wire flags (omission/dry-run/healing/no-change
// policy), not a state machine — folding them into an enum would reshape
// the stable payload.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is an independent wire flag on the stable result shape"
)]
pub struct UnifiedEditResult {
    /// The target kind that was edited (the stable wire token:
    /// `doc | issue | archived | plain`).
    pub target: TargetKind,
    /// The resulting document text — present only when the caller asked
    /// for it (`include_text`). The agent already holds the pre-edit
    /// text it read to get the version token; the full document rides
    /// the response only on explicit opt-in (the CLI human rendering
    /// passes `true`; CLI `--json` opts in with `--include-text`).
    /// Re-read on demand is one `read` call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Whether [`Self::text`] was omitted by the text policy. `true`
    /// when the caller did not opt into the full document — the flag
    /// lets clients distinguish an omitted payload from a missing one.
    /// Omitted when false.
    #[serde(default, skip_serializing_if = "crate::warning::is_false")]
    pub text_omitted: bool,
    /// For an applied edit, the SHA-256 version of the resulting
    /// document bytes (computed even when [`Self::text`] is omitted);
    /// for a simulated dry run, the pre-edit snapshot version token.
    pub version: String,
    /// Whether the resulting bytes differ from the source snapshot.
    pub changed: bool,
    /// Number of operations in the applied batch. Omitted when it
    /// duplicates a non-empty [`Self::ops`] verdict array; kept for
    /// element and delegated batches whose `ops` is empty.
    pub operation_count: usize,
    /// The operation kinds in caller order. Omitted when they duplicate
    /// a non-empty [`Self::ops`] verdict array; kept for element and
    /// delegated batches whose `ops` is empty.
    pub kinds: Vec<UnifiedEditKind>,
    /// One passing verdict per applied operation, in caller order.
    /// On a rejected batch the verdicts travel on
    /// [`UnifiedEditError::Rejected`] instead. Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ops: Vec<crate::edit_batch::OpVerdict>,
    /// The canonical history action when persistence added one entry;
    /// omitted when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_entry: Option<String>,
    /// True when the request was a dry run (nothing was written);
    /// omitted when false.
    #[serde(default, skip_serializing_if = "crate::warning::is_false")]
    pub dry_run: bool,
    /// How the edit's target was matched: `exact | whitespace |
    /// similarity`. `Exact` is the default and is omitted; tolerant
    /// results carry [`Self::verify_hint`].
    #[serde(default)]
    pub match_kind: crate::line_edit::MatchKind,
    /// The similarity score in `[0, 1]` when the similarity tier
    /// produced the match; `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f64>,
    /// The "verify the edit" confidence hint: `Some(...)` for
    /// approximate (whitespace/similarity) matches, `None` for exact
    /// matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_hint: Option<&'static str>,
    /// Whether the edit was repaired by the healing pass.
    /// RESERVED `false` until the capability-gated healing path lands —
    /// the field rides the payload so healing slots into the existing
    /// shape without a second migration.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub did_heal: bool,
    /// Deterministic re-parse/lint findings after the apply (HEJ-Robust
    /// contract, arXiv:2605.02215): a tolerant (whitespace/similarity)
    /// apply returns the findings of the resulting text so the caller
    /// can verify functionally, not just by similarity. Empty for exact
    /// matches and for the versioned-batch path (which resolves exact
    /// line coordinates, no tolerant tier).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verify: Vec<VerifyFinding>,
    /// Per-op element outcome reports for folded element operations
    /// — details, keys, and category-move paths in input
    /// order. Empty for coordinate-only batches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elements: Vec<crate::element_ops::ElementOpReport>,
    /// The "bookkeeping compile check" report: whether the
    /// resulting text re-parses. Always computed for a successful
    /// apply; `false` is an anomaly (the batch validates its output).
    /// Omitted when true.
    #[serde(default, skip_serializing_if = "is_true")]
    pub reparse_ok: bool,
    /// The lint findings the mutation INTRODUCED vs the pre-edit
    /// baseline over the default markdownlint rules — the deterministic
    /// "0 new" gate of the verification report: a doc that
    /// starts dirty reports its pre-existing findings on no later
    /// edit. Bounded (a count, never findings). Omitted when zero.
    #[serde(default, skip_serializing_if = "crate::warning::is_zero")]
    pub new_lint_findings: usize,
    /// Forward links of the resulting text that resolve through the
    /// FRESH (post-mutation) graph. Omitted when zero.
    #[serde(default, skip_serializing_if = "crate::warning::is_zero")]
    pub links_resolved: usize,
    /// Forward links of the resulting text that resolve to nothing
    /// (external URLs are never counted). Omitted when zero.
    #[serde(default, skip_serializing_if = "crate::warning::is_zero")]
    pub links_broken: usize,
    /// Whether `links_resolved`/`links_broken` were computed from a
    /// fresh post-mutation graph build. `false` when the
    /// vault graph could not be built — the counts then sit at their
    /// 0/0 initialization and must NOT be read as "no forward links".
    /// Omitted when true.
    #[serde(default, skip_serializing_if = "is_true")]
    pub links_verified: bool,
    /// Structured warnings attached to the result. For an applied edit
    /// and a changed `dry_run` simulation, these are the artifact
    /// findings the mutation introduced (the delta: markdown, schema,
    /// and Error-severity conformance findings), computed on the
    /// finalised candidate a write would persist. A delegated `dry_run`
    /// also carries one structured `NOT-SIMULATED` warning per
    /// delegated operation — not an artifact finding, because the
    /// operation is neither simulated nor validated. Bounded:
    /// [`Self::warnings_count`] carries the pre-truncation total when
    /// truncated and [`Self::warnings_truncated`] the truncation flag.
    /// Omitted when empty; a warning on the edited target itself omits
    /// its `path`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<crate::warning::Warning>,
    /// Total warnings before truncation; emitted only when truncated
    /// (absent means equal to `warnings.len()`).
    #[serde(default, skip_serializing_if = "crate::warning::is_zero")]
    pub warnings_count: usize,
    /// Whether [`Self::warnings`] was truncated to the cap; omitted when
    /// false.
    #[serde(default, skip_serializing_if = "crate::warning::is_false")]
    pub warnings_truncated: bool,
    /// Loud edit-mechanics advisories for a batch that applies but
    /// changes the line structure beyond a pure content swap: `replace`
    /// splices whose payload drops or adds the selected
    /// range's trailing separator or changes its newline count — the
    /// note names the class and the real shift of the following lines.
    /// Empty for a clean batch (a byte-exact no-op and a same-structure
    /// replacement included); `update` never warns (it preserves the
    /// range's termination).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advisories: Vec<String>,
    /// Vault-relative display path of the edited target, used only to
    /// omit target-self warning paths on the wire; never serialized.
    #[serde(skip)]
    #[schemars(skip)]
    target_display_path: Option<String>,
}

/// `skip_serializing_if` helper: a true default stays off the wire.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires fn(&bool) -> bool"
)]
const fn is_true(value: &bool) -> bool {
    *value
}

/// `skip_serializing_if` helper for borrowed slices.
const fn slice_is_empty<T>(value: &&[T]) -> bool {
    value.is_empty()
}

/// One warning of an edit result: the target's own warning omits its
/// `path`; any other path stays vault-relative.
struct EditWarning<'a> {
    warning: &'a crate::warning::Warning,
    target_display_path: Option<&'a str>,
}

impl Serialize for EditWarning<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct as _;
        let omit_path = self.target_display_path == Some(self.warning.path.as_str());
        let mut state = serializer.serialize_struct("Warning", if omit_path { 6 } else { 7 })?;
        state.serialize_field("rule", &self.warning.rule)?;
        state.serialize_field("severity", &self.warning.severity)?;
        if !omit_path {
            state.serialize_field("path", &self.warning.path)?;
        }
        state.serialize_field("line", &self.warning.line)?;
        state.serialize_field("column", &self.warning.column)?;
        state.serialize_field("message", &self.warning.message)?;
        state.serialize_field("fix", &self.warning.fix)?;
        state.end()
    }
}

/// The edit result's warning list with target-self paths omitted.
struct EditWarnings<'a> {
    warnings: &'a [crate::warning::Warning],
    target_display_path: Option<&'a str>,
}

impl Serialize for EditWarnings<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq as _;
        let mut sequence = serializer.serialize_seq(Some(self.warnings.len()))?;
        for warning in self.warnings {
            sequence.serialize_element(&EditWarning {
                warning,
                target_display_path: self.target_display_path,
            })?;
        }
        sequence.end()
    }
}

/// The wire projection of [`UnifiedEditResult`]: default-valued fields
/// omitted, `operation_count`/`kinds` omitted when they duplicate a
/// non-empty `ops` verdict array, and target-self warning paths
/// omitted.
#[derive(Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is an independent wire flag on the stable result shape"
)]
struct UnifiedEditResultWire<'a> {
    target: TargetKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<&'a str>,
    #[serde(skip_serializing_if = "crate::warning::is_false")]
    text_omitted: bool,
    version: &'a str,
    changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kinds: Option<&'a [UnifiedEditKind]>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    ops: &'a [OpVerdict],
    #[serde(skip_serializing_if = "Option::is_none")]
    history_entry: Option<&'a str>,
    #[serde(skip_serializing_if = "crate::warning::is_false")]
    dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    match_kind: Option<crate::line_edit::MatchKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    similarity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verify_hint: Option<&'static str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    did_heal: bool,
    #[serde(skip_serializing_if = "slice_is_empty")]
    verify: &'a [VerifyFinding],
    #[serde(skip_serializing_if = "slice_is_empty")]
    elements: &'a [crate::element_ops::ElementOpReport],
    #[serde(skip_serializing_if = "is_true")]
    reparse_ok: bool,
    #[serde(skip_serializing_if = "crate::warning::is_zero")]
    new_lint_findings: usize,
    #[serde(skip_serializing_if = "crate::warning::is_zero")]
    links_resolved: usize,
    #[serde(skip_serializing_if = "crate::warning::is_zero")]
    links_broken: usize,
    #[serde(skip_serializing_if = "is_true")]
    links_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    warnings: Option<EditWarnings<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warnings_count: Option<usize>,
    #[serde(skip_serializing_if = "crate::warning::is_false")]
    warnings_truncated: bool,
    #[serde(skip_serializing_if = "slice_is_empty")]
    advisories: &'a [String],
}

impl Serialize for UnifiedEditResult {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let ops_cover_count = !self.ops.is_empty()
            && self.operation_count == self.ops.len()
            && self.kinds.len() == self.ops.len()
            && self
                .kinds
                .iter()
                .zip(self.ops.iter())
                .all(|(kind, verdict)| *kind == UnifiedEditKind::from(verdict.kind));
        let warnings_count = (self.warnings_count != self.warnings.len()
            || self.warnings_truncated)
            .then_some(self.warnings_count);
        UnifiedEditResultWire {
            target: self.target,
            text: self.text.as_deref(),
            text_omitted: self.text_omitted,
            version: &self.version,
            changed: self.changed,
            operation_count: (!ops_cover_count).then_some(self.operation_count),
            kinds: (!ops_cover_count).then_some(self.kinds.as_slice()),
            ops: &self.ops,
            history_entry: self.history_entry.as_deref(),
            dry_run: self.dry_run,
            match_kind: (self.match_kind != crate::line_edit::MatchKind::Exact)
                .then_some(self.match_kind),
            similarity: self.similarity,
            verify_hint: self.verify_hint,
            did_heal: self.did_heal,
            verify: &self.verify,
            elements: &self.elements,
            reparse_ok: self.reparse_ok,
            new_lint_findings: self.new_lint_findings,
            links_resolved: self.links_resolved,
            links_broken: self.links_broken,
            links_verified: self.links_verified,
            warnings: (!self.warnings.is_empty()).then(|| EditWarnings {
                warnings: &self.warnings,
                target_display_path: self.target_display_path.as_deref(),
            }),
            warnings_count,
            warnings_truncated: self.warnings_truncated,
            advisories: &self.advisories,
        }
        .serialize(serializer)
    }
}

impl UnifiedEditResult {
    /// Build the confidence fields for a tolerant match:
    /// the match class, the similarity score when applicable, and the
    /// `verify the edit` hint when the match was approximate. Exact
    /// matches carry no hint.
    #[must_use]
    pub const fn with_match(mut self, match_kind: crate::line_edit::MatchKind) -> Self {
        self.match_kind = match_kind;
        match match_kind {
            crate::line_edit::MatchKind::Exact => {
                self.similarity = None;
                self.verify_hint = None;
            }
            crate::line_edit::MatchKind::Whitespace => {
                self.similarity = None;
                self.verify_hint = Some("matched with whitespace normalization — verify the edit");
            }
            crate::line_edit::MatchKind::Similarity => {
                self.verify_hint = Some(
                    "matched with similarity — verify the edit (re-parse, lint, and check links)",
                );
            }
            // Reserved healing arm: never produced by the current
            // cascade; the verify hint keeps the caller in the loop if
            // the healing path ever lands.
            crate::line_edit::MatchKind::Healed => {
                self.similarity = None;
                self.verify_hint = Some("matched after healing — verify the edit");
            }
        }
        self
    }

    /// Run the deterministic re-parse/lint verification after a tolerant
    /// apply (HEJ-Robust, arXiv:2605.02215): `verify` carries the
    /// findings of the resulting text. Exact matches run nothing and
    /// keep `verify` empty.
    #[must_use]
    pub fn with_verify(mut self, text: &str, span: crate::edit_ops::SpanOwnership) -> Self {
        if self.match_kind.is_approximate() {
            let rules = crate::lint::MarkdownRules::default();
            let findings = crate::lint::lint_markdown_scoped(text, &rules, span);
            self.verify = findings.iter().map(VerifyFinding::from_finding).collect();
        }
        self
    }

    /// Apply the response text policy: with
    /// `include_text: false` the full document is dropped from the
    /// payload and `text_omitted` reports the omission; with `true` the
    /// text rides the result and the flag is `false`. Call at the very
    /// end of each seam — `with_verify` needs the text while present.
    #[must_use]
    pub fn apply_text_policy(mut self, include_text: bool) -> Self {
        self.text_omitted = !include_text;
        if !include_text {
            self.text = None;
        }
        self
    }

    /// Compute the "bookkeeping compile check" report fields
    /// — `reparse_ok`, `new_lint_findings`,
    /// `links_resolved`, and `links_broken` over the resulting text.
    /// Call while the text is still present — i.e. BEFORE
    /// [`Self::apply_text_policy`], which every seam does in this
    /// order. `source_path` is the edited document's vault-relative path:
    /// markdown forward links resolve STRICTLY relative to it (no stem or
    /// vault-root fallback), so a root-form destination is reported
    /// broken. `before` is the target's PRE-EDIT text: the lint figure
    /// is the TRUE delta the mutation introduced (a dirty source reports
    /// no pre-existing findings as "new"), and the link
    /// resolution rides a FRESH post-mutation graph build —
    /// never the cache, which can serve a stale pre-edit graph under
    /// `graph.stale_policy = notify`; on a graph-build failure the
    /// counts stay 0/0 and `links_verified` reports the skipped link
    /// verification instead of implying "no forward links"). External
    /// URLs are never counted.
    #[must_use]
    pub fn with_edit_verification(
        mut self,
        vault: &crate::vault::Vault,
        source_path: &str,
        before: &str,
        span: crate::edit_ops::SpanOwnership,
    ) -> Self {
        let Some(text) = self.text.as_deref() else {
            self.reparse_ok = false;
            return self;
        };
        self.reparse_ok = crate::parse::parse_frontmatter(text).is_ok();
        let rules = crate::lint::MarkdownRules::default();
        let baseline = crate::lint::lint_markdown_scoped(before, &rules, span);
        let findings = crate::lint::lint_markdown_scoped(text, &rules, span);
        self.new_lint_findings = crate::edit_batch::new_lint_findings(&baseline, &findings).len();
        match crate::graph::build_vault_graph(vault) {
            Ok(graph) => {
                self.links_verified = true;
                let mut resolved = 0usize;
                let mut broken = 0usize;
                for link in crate::parse::extract_wikilinks(text) {
                    if graph.resolve_target(&link.target).is_some() {
                        resolved += 1;
                    } else {
                        broken += 1;
                    }
                }
                for link in crate::parse::extract_markdown_links(text) {
                    if crate::graph::is_external_url(&link.uri) {
                        continue;
                    }
                    if graph.resolve_md_uri(source_path, &link.uri).is_some() {
                        resolved += 1;
                    } else {
                        broken += 1;
                    }
                }
                self.links_resolved = resolved;
                self.links_broken = broken;
            }
            Err(_) => {
                // A graph-build failure must be VISIBLE, not a silent
                // 0/0: `links_verified: false` tells the caller the
                // counts are unreliable.
                self.links_verified = false;
            }
        }
        self
    }

    /// A zero-value fixture for tests and tooling that must construct a
    /// complete result; `match_kind`/`similarity`/`verify_hint` follow
    /// the exact-match defaults.
    #[must_use]
    pub const fn default_fixture() -> Self {
        Self {
            target: TargetKind::PlainMarkdown,
            text: Some(String::new()),
            text_omitted: false,
            version: String::new(),
            changed: false,
            operation_count: 0,
            kinds: Vec::new(),
            ops: Vec::new(),
            history_entry: None,
            dry_run: false,
            match_kind: crate::line_edit::MatchKind::Exact,
            similarity: None,
            verify_hint: None,
            did_heal: false,
            verify: Vec::new(),
            elements: Vec::new(),
            reparse_ok: true,
            new_lint_findings: 0,
            links_resolved: 0,
            links_broken: 0,
            links_verified: false,
            warnings: Vec::new(),
            warnings_count: 0,
            warnings_truncated: false,
            advisories: Vec::new(),
            target_display_path: None,
        }
    }
}

impl From<crate::edit_batch::BatchResult> for UnifiedEditResult {
    fn from(result: crate::edit_batch::BatchResult) -> Self {
        let target = result.kind();
        let bounded = crate::warning::BoundedWarnings::new(result.warnings);
        Self {
            target,
            text: Some(result.text),
            text_omitted: false,
            version: result.version,
            changed: result.changed,
            operation_count: result.operation_count,
            kinds: result
                .kinds
                .iter()
                .copied()
                .map(UnifiedEditKind::from)
                .collect(),
            ops: result.ops,
            history_entry: result.history_entry,
            dry_run: false,
            match_kind: crate::line_edit::MatchKind::Exact,
            similarity: None,
            verify_hint: None,
            did_heal: false,
            verify: Vec::new(),
            elements: Vec::new(),
            reparse_ok: true,
            new_lint_findings: 0,
            links_resolved: 0,
            links_broken: 0,
            links_verified: false,
            warnings: bounded.warnings,
            warnings_count: bounded.count,
            warnings_truncated: bounded.truncated,
            advisories: Vec::new(),
            target_display_path: None,
        }
    }
}

/// The structured rejection of a batch edit: no bytes were
/// written, and `ops` carries one verdict per input operation in input
/// order — each failure with its reason and a recovery suggestion. The
/// shape is serializable and stable so downstream verification reports
/// and telemetry can consume it directly; the
/// MCP surface returns exactly this JSON as the error message and the
/// CLI prints the same verdicts as a table.
///
/// Design A makes this THE one wire error envelope of the
/// edit family: every tool-level failure renders as this shape, and the
/// envelope carries the target's pre-edit snapshot `version` whenever a
/// snapshot exists — the agent needs it to re-read and retry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct UnifiedEditRejection {
    /// Always `false`: a rejected batch writes nothing.
    pub applied: bool,
    /// One-line summary: how many operations failed and that nothing
    /// was written.
    pub error: String,
    /// One verdict per input operation, in input order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ops: Vec<crate::edit_batch::OpVerdict>,
    /// The target's pre-edit snapshot version token — present whenever
    /// a snapshot exists for the failed call (absent when the target
    /// itself could not be resolved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The typed precondition class that produced this rejection
    /// (`precondition_required` / `precondition_failed`) when the
    /// version gate is the cause — the class carrier for the
    /// seams whose rejection is the per-op verdict shape. `None` for
    /// every other rejection. NOT serialized: the wire envelope keeps
    /// its frozen bytes; this feeds telemetry in-process.
    #[serde(skip)]
    #[schemars(skip)]
    pub class: Option<String>,
}

impl From<Vec<OpVerdict>> for UnifiedEditRejection {
    fn from(verdicts: Vec<OpVerdict>) -> Self {
        Self {
            applied: false,
            error: crate::edit_batch::render_rejection(&verdicts),
            ops: verdicts,
            version: None,
            class: None,
        }
    }
}

impl From<EditBatchError> for UnifiedEditError {
    fn from(error: EditBatchError) -> Self {
        match error {
            EditBatchError::Rejected { verdicts } => Self::Rejected(verdicts.into()),
            other => Self::Batch(other),
        }
    }
}

impl UnifiedEditError {
    /// Stamp the pre-edit snapshot version into this error's rejection
    /// envelope: called by the edit seams once the
    /// snapshot is in hand so every rejection carries the token the
    /// agent needs to re-read. A `version` already present is kept.
    #[must_use]
    pub fn with_rejection_version(self, version: &str) -> Self {
        match self {
            Self::Rejected(mut rejection) => {
                if rejection.version.is_none() {
                    rejection.version = Some(version.to_string());
                }
                Self::Rejected(rejection)
            }
            other => other,
        }
    }
}

/// Errors from a unified edit.
#[derive(Debug, Error)]
pub enum UnifiedEditError {
    /// The target reference could not be resolved.
    #[error(transparent)]
    Resolve(#[from] TargetError),
    /// The snapshot could not be built from the target.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
    /// The batch was rejected before anything was written: one
    /// structured verdict per operation, failures carrying a reason and
    /// a recovery suggestion.
    #[error("{}", .0.error)]
    Rejected(UnifiedEditRejection),
    /// A mutation precondition failed (the ONE policy seam,
    /// [`crate::mutation`]): the typed `precondition_required` /
    /// `precondition_failed` class with the current token and the named
    /// recovery call — the whole-batch shape when no operation exists to
    /// attribute the failure to.
    #[error(transparent)]
    Precondition(#[from] crate::mutation::PreconditionError),
    /// A whole-batch application failure that cannot be attributed to
    /// one operation (stale disk content under the target lock, output
    /// validation, persistence).
    #[error(transparent)]
    Batch(EditBatchError),
    /// The line target resolution failed (anchor/line syntax).
    #[error(transparent)]
    Line(#[from] LineEditError),
    /// A doc-domain failure inside the element-op seam (frontmatter /
    /// category folds ride `doc::read_doc` / the checked write path).
    #[error(transparent)]
    Docs(#[from] crate::doc::DocError),
    /// An issue-domain failure inside the element-op seam (the
    /// relationships family runs on issue targets too).
    #[error(transparent)]
    Issues(#[from] crate::issue::IssueError),
    /// A links-seam failure (the delegated two-entity pairs
    /// — supersedes and deps — write both entities through
    /// `crate::links`).
    #[error(transparent)]
    Links(#[from] crate::links::LinksError),
    /// An archive failure (archived-issue comment writes
    /// append the corrected record directly).
    #[error(transparent)]
    Archive(#[from] crate::archive::ArchiveError),
    /// The comment author identity failed to resolve (the git-identity
    /// chain: `NASK_ACTOR` -> vault `author:` -> git user.name).
    #[error(transparent)]
    Author(#[from] crate::author::AuthorError),
}

/// The unified read: resolve the target, build its snapshot, and return
/// the numbered surface with the target identity.
///
/// # Errors
///
/// [`UnifiedReadError::Resolve`] when the reference matches no target;
/// [`UnifiedReadError::Snapshot`] when the target cannot be parsed as a
/// snapshot; [`UnifiedReadError::Read`] for degenerate ranges.
pub fn read(
    vault: &crate::vault::Vault,
    reference: &str,
    options: UnifiedReadOptions,
) -> Result<UnifiedRead, UnifiedReadError> {
    let target = crate::target::resolve(vault, reference)?;
    let snapshot = Snapshot::read(vault, &target)?;
    let read = snapshot.numbered_read(options.range, options.all)?;
    let map = section_map(&snapshot);
    Ok(UnifiedRead {
        map,
        read,
        target: target.kind(),
    })
}

/// Build the canonical section map over a snapshot: one
/// entry per structural section, in document order, with the protected
/// marker and the per-section link inventory rendered from the
/// canonical link extraction (`parse::extract_wikilinks` /
/// `extract_markdown_links` over the section's byte span — no
/// re-implementations). Byte-range protected markers intersect the
/// section's byte span.
fn section_map(snapshot: &Snapshot) -> Vec<SectionMapEntry> {
    let text = snapshot.text();
    snapshot
        .sections()
        .iter()
        .map(|section| {
            let section_text = &text[section.start..section.end];
            let mut links: Vec<String> = crate::parse::extract_wikilinks(section_text)
                .into_iter()
                .map(|link| link.target)
                .chain(
                    crate::parse::extract_markdown_links(section_text)
                        .into_iter()
                        .filter(|link| !crate::graph::is_external_url(&link.uri))
                        .map(|link| link.uri),
                )
                .collect();
            links.sort();
            links.dedup();
            let protected = snapshot
                .protected_ranges()
                .iter()
                .any(|range| range.overlaps(section.start, section.end));
            SectionMapEntry {
                path: section.path.clone(),
                level: section.level,
                start_line: section.start_line,
                end_line: section.end_line,
                protected,
                links,
            }
        })
        .collect()
}

/// The `map` view: the canonical section map plus the version token —
/// bounded structure, no body lines.
fn map_view(vault: &crate::vault::Vault, reference: &str) -> Result<ReadMapResult, ReadViewError> {
    let full = read(vault, reference, UnifiedReadOptions::default())?;
    let UnifiedRead { read, map, .. } = full;
    let crate::edit_batch::NumberedRead {
        id,
        path,
        title,
        doc_type,
        status,
        version,
        total_lines,
        ..
    } = read;
    Ok(ReadMapResult {
        map,
        id,
        path,
        title,
        doc_type,
        status,
        version,
        total_lines,
    })
}

/// The `markdown` view: the canonical document text — the version
/// preimage — for every target kind. Docs render through
/// `Document::to_markdown()`, live and archived issues through
/// `render_issue`, and plain Markdown serves its raw text; the served
/// version is the SHA-256 of the served content, so the payload is
/// self-binding. The caller's reference is resolved ONCE (the dispatch's
/// `Target`): the view loads the file that resolution named instead of
/// re-resolving the raw string through a second resolver. The read cache
/// participates in `full`/`slice` alone, so this view never consults it
/// and never stores a head.
fn markdown_view(
    vault: &crate::vault::Vault,
    target: &Target,
) -> Result<ReadMarkdownResult, ReadViewError> {
    match target.kind() {
        TargetKind::ImportedDoc => {
            let doc = crate::doc::read_doc_at(target.path())?;
            let content = doc.doc.to_markdown();
            let version = crate::edit_batch::version_for(&content);
            Ok(ReadMarkdownResult {
                id: crate::doc::reported_id(vault, &doc),
                version,
                content,
            })
        }
        TargetKind::LiveIssue | TargetKind::ArchivedIssue => {
            let issue = read_target_issue(vault, target)?;
            let content = crate::issue::render_issue(&issue);
            let version = crate::edit_batch::version_for(&content);
            Ok(ReadMarkdownResult {
                id: Some(issue.id),
                version,
                content,
            })
        }
        TargetKind::PlainMarkdown => {
            let content = std::fs::read_to_string(target.path())?;
            let version = crate::edit_batch::version_for(&content);
            Ok(ReadMarkdownResult {
                id: None,
                version,
                content,
            })
        }
    }
}

/// Read the issue a resolved target names — the live file the resolver
/// chose, or the archived record by id — without resolving the caller's
/// reference again.
fn read_target_issue(
    vault: &crate::vault::Vault,
    target: &Target,
) -> Result<crate::issue::Issue, crate::issue::IssueError> {
    match target.kind() {
        // The resolver already chose the file. Never hand the id back to
        // `issue::read_issue`: it re-resolves through `find_issue_path`,
        // a stem matcher, so it can serve another file that shares the
        // id or fail on a renamed file.
        TargetKind::LiveIssue => crate::issue::read_issue_at(target.path()),
        // The archive record is keyed by id; `target.path()` names the
        // JSONL log, not a Markdown record.
        TargetKind::ArchivedIssue => {
            let id = target.identifier().unwrap_or_default();
            crate::archive::read_archived(vault, id)?
                .ok_or_else(|| crate::issue::IssueError::NotFound(id.to_string()))
        }
        // Issue-only helper: the doc kinds are refused by name.
        TargetKind::ImportedDoc | TargetKind::PlainMarkdown => Err(
            crate::issue::IssueError::NotFound(target.path().display().to_string()),
        ),
    }
}

/// The `version` view: the bare token fetch — identity plus the current
/// canonical version, at constant cost. The token is the cooked read's
/// own (one canonical-version computation), with the document text
/// dropped; like the cooked read, the view never consults or stores the
/// read cache.
fn version_view(
    vault: &crate::vault::Vault,
    target: &Target,
) -> Result<ReadVersionResult, ReadViewError> {
    let markdown = markdown_view(vault, target)?;
    Ok(ReadVersionResult {
        id: markdown.id,
        version: markdown.version,
    })
}

/// The `slice` view: the canonical map plus one targeted slice. The
/// section target resolves FROM the map — an exact heading-path match
/// first (multiple exact matches are ambiguous and error loudly naming
/// every candidate's line range), then the unique-leaf fallback: when no
/// entry matches the root-anchored path exactly, the query's LAST
/// segment is matched against every section's leaf, so a bare leaf
/// (`--section Details`) resolves a uniquely named nested section
/// without a full-read fallback (several candidates reject loudly with
/// each path and line range; none keeps the loud not-found). Range
/// targets re-use the numbered read's bounds validation — an
/// out-of-bounds slice errors loudly with the document's line count
/// (invalid or ambiguous targets fail loudly with line/count
/// context). No tolerant prose matching: the heading path must equal a
/// map entry's path exactly, or match a unique leaf.
fn slice_view(
    vault: &crate::vault::Vault,
    reference: &str,
    options: &ReadViewOptions,
) -> Result<ReadSliceResult, ReadViewError> {
    let full = read(vault, reference, UnifiedReadOptions::default())?;
    let UnifiedRead {
        map,
        read: full_read,
        ..
    } = full;
    let map_total = full_read.total_lines;
    let (span, resolved_section) = if options.section.is_empty() {
        (options.range, None)
    } else {
        // A span-continuing section path is refused FIRST: the map's
        // leaf-resolution heuristics must never serve a path below the
        // managed `## Comments` span (the span is a tool-owned thread,
        // not part of the document section model). The door is keyed on
        // the resolved kind's span ownership: plain Markdown owns no
        // managed span, so its user sections named `Comments` stay
        // addressable.
        let target = crate::target::resolve(vault, reference)?;
        let snapshot = crate::edit_batch::Snapshot::read(vault, &target)
            .map_err(UnifiedReadError::Snapshot)?;
        let refs: Vec<&str> = options.section.iter().map(String::as_str).collect();
        if let Some(message) = crate::edit_ops::span_address_refusal(
            snapshot.text(),
            &refs,
            crate::edit_ops::SpanOwnership::for_context(target.protection_context(vault)),
        ) {
            return Err(ReadViewError::Invalid {
                view: ReadView::Slice,
                message,
            });
        }
        let (span, path) = resolve_slice_section(&map, &options.section, map_total)?;
        (Some(span), Some(path))
    };
    let sliced = read(
        vault,
        reference,
        UnifiedReadOptions {
            range: span,
            all: options.all,
        },
    )?;
    let crate::edit_batch::NumberedRead {
        id,
        path,
        title,
        doc_type,
        status,
        version,
        total_lines,
        lines,
        ..
    } = sliced.read;
    Ok(ReadSliceResult {
        // The map-free mode drops the orientation map from the payload;
        // the resolution above is payload-independent.
        map: if options.map_free { Vec::new() } else { map },
        id,
        path,
        title,
        doc_type,
        status,
        version,
        total_lines,
        range: span,
        section: resolved_section,
        lines,
    })
}

/// Resolve a slice's section selector against the canonical map: an
/// exact full-path match wins; otherwise the query's last segment is
/// matched against every section's leaf — a unique match resolves, and
/// both ambiguity and a no-match reject loudly with named candidates and
/// the document's line count.
fn resolve_slice_section(
    map: &[SectionMapEntry],
    section: &[String],
    map_total: usize,
) -> Result<((usize, usize), Vec<String>), ReadViewError> {
    let exact: Vec<&SectionMapEntry> = map.iter().filter(|entry| entry.path == section).collect();
    if let [single] = exact.as_slice() {
        return Ok(((single.start_line, single.end_line), single.path.clone()));
    }
    if exact.len() > 1 {
        let ranges: Vec<String> = exact
            .iter()
            .map(|entry| format!("lines {}..={}", entry.start_line, entry.end_line))
            .collect();
        return Err(ReadViewError::Invalid {
            view: ReadView::Slice,
            message: format!(
                "ambiguous section {section:?} — matches at {}; qualify with a \
                 longer heading path (the document has {map_total} lines)",
                ranges.join(", "),
            ),
        });
    }
    let leaf = section.last();
    let leaf_name = leaf.map_or_else(|| "(none)".to_string(), |leaf| format!("{leaf:?}"));
    let leaves: Vec<&SectionMapEntry> = map
        .iter()
        .filter(|entry| entry.path.last() == leaf)
        .collect();
    match leaves.as_slice() {
        [single] => Ok(((single.start_line, single.end_line), single.path.clone())),
        [] => {
            let top_level: Vec<String> = map
                .iter()
                .filter(|entry| entry.path.len() == 1)
                .map(|entry| entry.path[0].clone())
                .collect();
            Err(ReadViewError::Invalid {
                view: ReadView::Slice,
                message: format!(
                    "no section matching {section:?} — no section's leaf is {leaf_name} either; \
                     top-level sections found: {} (the document has {map_total} lines)",
                    if top_level.is_empty() {
                        "(none — the document has no headings)".to_string()
                    } else {
                        top_level.join(", ")
                    },
                ),
            })
        }
        multiple => {
            let candidates: Vec<String> = multiple
                .iter()
                .map(|entry| {
                    format!(
                        "{} (lines {}..={})",
                        entry.path.join(" > "),
                        entry.start_line,
                        entry.end_line
                    )
                })
                .collect();
            Err(ReadViewError::Invalid {
                view: ReadView::Slice,
                message: format!(
                    "ambiguous section leaf {leaf_name} — {} sections carry it: {}; \
                     qualify with a longer heading path (the document has {map_total} lines)",
                    candidates.len(),
                    candidates.join(", "),
                ),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// The list pagination window: the limit/offset mechanics shared by
// BOTH arms of the unified `list` surface (the retired doc_list/
// issue_list were unbounded).
// ---------------------------------------------------------------------------

/// A pagination window error (loud misuse, never a silent clamp).
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PaginateError {
    /// The caller asked for a zero-size page: `limit` must be at least
    /// 1 (the retired `issue_list` contract carries over).
    #[error("limit must be >= 1")]
    LimitZero,
}

/// The default result-window cap of the paginated read surfaces
/// (`search`, the unified `list`): the bounding default.
/// ONE constant so the transports and surfaces cannot drift — both
/// wire tools promise "default 20" in their served docs.
pub const DEFAULT_PAGE_LIMIT: usize = 20;

/// Apply the limit/offset window to a listing: skip `offset` items,
/// then keep at most `limit` (no cap when `limit` is `None`). An offset
/// past the end yields an empty page, not an error.
///
/// # Errors
///
/// [`PaginateError::LimitZero`] when `limit` is `Some(0)`.
pub fn paginate<T>(
    items: Vec<T>,
    limit: Option<usize>,
    offset: usize,
) -> Result<Vec<T>, PaginateError> {
    if limit.is_some_and(|limit| limit == 0) {
        return Err(PaginateError::LimitZero);
    }
    Ok(items
        .into_iter()
        .skip(offset)
        .take(limit.unwrap_or(usize::MAX))
        .collect())
}

// ---------------------------------------------------------------------------
// The read view engine: the ONE `read` surface switches over the view
// catalogue — the unchanged numbered read
// (`full`, the default), the map/slice/traversal views, and the
// structured views that absorb the retired doc_read family —
// `doc_category_get` and the frontmatter
// get/list pair fold into `meta`). Each view's served target kinds are
// declared once in [`ReadView::served_kinds`] — the kind gate reads that
// declaration, never this prose.
// ---------------------------------------------------------------------------

/// The view of a [read_view] call (the read tool's view parameter). Each value documents the parameters it accepts and the result shape it serves; a parameter that does not apply to the chosen view is rejected loudly, never silently ignored. The values are stable wire identifiers — renames are breaking changes.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    serde::Deserialize,
    Serialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::doc_markdown,
    reason = "model-facing schema text is plain prose with no markdown backticks"
)]
pub enum ReadView {
    /// The numbered full-document read — the default over any target kind (docs, issues, archived issues, plain Markdown). Numbered lines are capped at 2,000 characters per line and the default read caps at 2,048 lines; range disables the 2,048-line cap only; the 2,000-character per-line cap remains. Accepted parameters: range, all, refresh, map_free.
    #[default]
    Full,
    /// The canonical section map only — bounded structure (paths, levels, line ranges, protected markers, link inventories) plus the version token, no body lines. Accepted parameters: none.
    Map,
    /// The canonical section map plus one targeted slice: a section (by heading path) or a line range, resolved from the map with loud bounds. A slice span is explicit, so the 2,048-line cap does not apply; the 2,000-character per-line cap remains. Accepted parameters: exactly one of section or range, plus all, refresh, and map_free.
    Slice,
    /// The cooked read: the canonical document text — the version preimage (to_markdown() for docs, render_issue for live and archived issues, the raw text for plain Markdown), frontmatter and folds included, for every target kind. No map, no line numbers, no metrics, no byte fields, no caps, no markers. Accepted parameters: none.
    Markdown,
    /// The bare version-token fetch: {view, id, version} at constant cost, with no body — live docs and issues, archived ids, and plain Markdown. Metadata-class: never stubs. Accepted parameters: none.
    Version,
    /// Doc or live-issue metadata: identity, type, title, status, every frontmatter field as an ordered key/value list in source order, and (for research-note docs) the category. Accepted parameters: none.
    Meta,
    /// One section's markdown by heading path (children included) over the target's canonical text. Serves docs, live and archived issues, and plain Markdown. Accepted parameters: section (optional — an empty path reads the whole body).
    Section,
    /// The first GFM table of a section: header cells plus data rows. Serves docs, live and archived issues, and plain Markdown. Accepted parameters: section (required), rows.
    Table,
    /// The auto ## Table of Contents view — doc targets only (a non-doc target has no auto-TOC subject). Accepted parameters: none.
    Toc,
    /// The link neighborhood view of one graph node: imported docs (docs-tree documents and files declared in the managed_paths register), live issues, and archived issues; a plain Markdown target is not served by this view. Accepted parameters: none.
    Links,
    /// The link-integrity report of one file target (docs, issues, plain Markdown; archived records reject). Accepted parameters: none.
    Integrity,
    /// The typed N-hop neighborhood of one target: depth-, edge-, and direction-filtered, any resolvable target as the root. Accepted parameters: depth, edge, direction.
    Neighbors,
    /// The deterministic shortest typed path between two targets: to names the other endpoint. Accepted parameters: to (required), edge.
    Path,
    /// The deterministic whole-vault overview: doc-type and issue-status counts, archive/orphan/dangling totals with orphan and dangling previews capped at 10, the top linked clusters capped at 10 with at most 10 members each and truncation flags when a preview or member list was capped, and the link-integrity summary. Whole-vault — target is ignored and every per-doc parameter is rejected loudly. Accepted parameters: none.
    Overview,
    /// The git commits linked to an issue by commit-message references, resolved from the repository history and bounded by git_links.max_commits (default 5000); the target is an issue id and the payload carries the same id, commit list, and truncated flag the issue-links porcelain serves. Accepted parameters: none.
    Commits,
}

impl ReadView {
    /// The lowercase wire value (error messages, route discriminators).
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Map => "map",
            Self::Slice => "slice",
            Self::Markdown => "markdown",
            Self::Version => "version",
            Self::Meta => "meta",
            Self::Section => "section",
            Self::Table => "table",
            Self::Toc => "toc",
            Self::Links => "links",
            Self::Integrity => "integrity",
            Self::Neighbors => "neighbors",
            Self::Path => "path",
            Self::Overview => "overview",
            Self::Commits => "commits",
        }
    }

    /// Every variant, in wire order — the registry the per-view kind
    /// declaration is walked over. Adding a variant updates this array,
    /// and [`Self::served_kinds`] (an exhaustive match) refuses to
    /// compile without a kind decision, so a new view cannot land
    /// undeclared.
    pub const ALL: [Self; 15] = [
        Self::Full,
        Self::Map,
        Self::Slice,
        Self::Markdown,
        Self::Version,
        Self::Meta,
        Self::Section,
        Self::Table,
        Self::Toc,
        Self::Links,
        Self::Integrity,
        Self::Neighbors,
        Self::Path,
        Self::Overview,
        Self::Commits,
    ];

    /// The per-view target-kind declaration: the kinds a kind-limited
    /// view serves, in wire order. `None` marks a kind-blind view — one
    /// that serves every kind or gates on another axis (whole-vault,
    /// file-scoped, traversal, issue-scoped). The kind gate and the
    /// registry walk read this ONE declaration, so a served set cannot
    /// drift between the gate and the tests.
    #[must_use]
    pub const fn served_kinds(self) -> Option<&'static [TargetKind]> {
        match self {
            Self::Meta => Some(&[TargetKind::ImportedDoc, TargetKind::LiveIssue]),
            Self::Section | Self::Table => Some(&[
                TargetKind::ImportedDoc,
                TargetKind::LiveIssue,
                TargetKind::ArchivedIssue,
                TargetKind::PlainMarkdown,
            ]),
            Self::Toc => Some(&[TargetKind::ImportedDoc]),
            Self::Links => Some(&[
                TargetKind::ImportedDoc,
                TargetKind::LiveIssue,
                TargetKind::ArchivedIssue,
            ]),
            Self::Full
            | Self::Map
            | Self::Slice
            | Self::Markdown
            | Self::Version
            | Self::Integrity
            | Self::Neighbors
            | Self::Path
            | Self::Overview
            | Self::Commits => None,
        }
    }
}

impl std::fmt::Display for ReadView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.wire_name())
    }
}

/// Per-view parameters of a [`read_view`] call. Every parameter belongs
/// to specific views; misuse is a loud [`ReadViewError::Invalid`], never
/// a silent ignore.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadViewOptions {
    /// 1-based inclusive line range in full-document coordinates
    /// (`[lo, hi]`); disables the 2,048-line default cap only; the
    /// 2,000-character per-line cap remains. `full` and `slice` only.
    pub range: Option<(usize, usize)>,
    /// Include hidden protected lines (History/Comments sections and
    /// managed frontmatter fields), each flagged `protected`. `full`
    /// and `slice` only.
    pub all: bool,
    /// Root-anchored heading path of the target section (each segment a
    /// heading title, matched exactly, first match wins). `section` and
    /// `table` only.
    pub section: Vec<String>,
    /// 1-based inclusive data-row range (`[lo, hi]`) slicing the
    /// section's table rows below the header; `None` returns every row
    /// (the retired whole-table shape). `table` only.
    pub rows: Option<(usize, usize)>,
    /// The hop depth (1..=3); neighbors only. Defaults to 1.
    pub depth: Option<usize>,
    /// The edge filter name (all | wikilink | related | supersedes | blocked_by | blocks); neighbors and path only. Defaults to all.
    #[expect(
        clippy::doc_markdown,
        reason = "model-facing schema text is plain prose with no markdown backticks"
    )]
    pub edge: Option<String>,
    /// The direction (`both` | `in` | `out`); `neighbors` only.
    /// Defaults to `both`.
    pub direction: Option<String>,
    /// The other path endpoint reference; `path` only.
    pub to: Option<String>,
    /// Bypass the `file_unchanged` stub: serve the body even when this
    /// session already received the same version and span (the documented
    /// recovery after session churn or compaction). `full` and `slice`
    /// only — the stub participates in those views alone.
    pub refresh: bool,
    /// Omit the canonical section map from the payload (the map-free
    /// mode): `full` and `slice` serve `map: []` instead of the section
    /// inventory, for a smaller per-call payload when the caller only
    /// needs the lines (the slice still resolves FROM the map — the
    /// resolution is payload-independent). The `map` view serves the map
    /// by definition and rejects the flag loudly.
    pub map_free: bool,
}

/// The view-switched result of [`read_view`]: one enum so the ONE `read`
/// tool returns ONE typed surface (rmcp requires a single result type
/// per tool). Internally tagged — every payload carries its `"view"`
/// discriminator on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum ReadViewResult {
    /// The numbered full-document read (the default view), leading with
    /// the canonical section map.
    Full(UnifiedRead),
    /// The canonical section map only — bounded structure.
    Map(ReadMapResult),
    /// The canonical section map plus one targeted slice.
    Slice(ReadSliceResult),
    /// The cooked read: the canonical document text (the version
    /// preimage) plus identity and the version token.
    Markdown(ReadMarkdownResult),
    /// The bare version-token fetch: identity plus the version token at
    /// constant cost.
    Version(ReadVersionResult),
    /// Doc or live-issue metadata + frontmatter inventory + category
    /// (research-note docs only).
    Meta(DocMetaResult),
    /// One section's markdown over the target's canonical text (docs,
    /// live and archived issues, plain Markdown).
    Section(DocSectionResult),
    /// The first GFM table of a section (docs, live and archived
    /// issues, plain Markdown).
    Table(DocTableResult),
    /// The auto table of contents (doc targets).
    Toc(DocTocResult),
    /// The link neighborhood of one graph node (docs, live and archived
    /// issues).
    Links(DocLinksResult),
    /// The link-integrity report (file targets — docs, issues, plain
    /// Markdown; archived records reject).
    Integrity(DocIntegrityResult),
    /// The typed N-hop neighborhood (any resolvable target).
    Neighbors(NeighborsViewResult),
    /// The shortest typed path between two targets.
    Path(PathViewResult),
    /// The deterministic whole-vault overview.
    Overview(crate::graph::VaultOverview),
    /// The git commits linked to an issue by commit-message references.
    Commits(ReadCommitsResult),
    /// The repeated-read stub of an unchanged body.
    FileUnchanged(FileUnchangedStub),
}

/// Result of the `map` view: the canonical section map plus identity
/// and version metadata — bounded structure, no body lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ReadMapResult {
    /// Every structural section, in document order.
    pub map: Vec<SectionMapEntry>,
    /// The target's identity: the frontmatter id when it has one; absent
    /// for a register entry, whose register key is its identity.
    pub id: Option<String>,
    /// Absolute path of the target file.
    pub path: std::path::PathBuf,
    /// Display title (frontmatter `title`, first body H1, or the stem).
    pub title: String,
    /// The doc type the target names: the register entry's declared type
    /// for a registered file, else the frontmatter `type`.
    pub doc_type: Option<String>,
    /// Frontmatter `status`, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// SHA-256 version token; bind edits with it.
    pub version: String,
    /// Total lines in the document (full-document coordinates).
    pub total_lines: usize,
}

/// Result of the `slice` view: the canonical section map plus one
/// targeted slice's lines, with full-document line numbers preserved so
/// the slice binds straight into the edit surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ReadSliceResult {
    /// The canonical section map (the slice resolves from it).
    pub map: Vec<SectionMapEntry>,
    /// The target's identity: the frontmatter id when it has one; absent
    /// for a register entry, whose register key is its identity.
    pub id: Option<String>,
    /// Absolute path of the target file.
    pub path: std::path::PathBuf,
    /// Display title (frontmatter `title`, first body H1, or the stem).
    pub title: String,
    /// The doc type the target names: the register entry's declared type
    /// for a registered file, else the frontmatter `type`.
    pub doc_type: Option<String>,
    /// Frontmatter `status`, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// SHA-256 version token; bind edits with it.
    pub version: String,
    /// Total lines in the document (full-document coordinates).
    pub total_lines: usize,
    /// The served 1-based inclusive line span (`Some` for both slice
    /// selectors — a section slice resolves to its span).
    pub range: Option<(usize, usize)>,
    /// The resolved section path when the slice targeted a section.
    pub section: Option<Vec<String>>,
    /// The slice's lines, in document order, full-document numbers —
    /// serialized per the same wire projection as the full view (the
    /// shared `serialize_slim_lines` serializer: LF `terminator`
    /// absent, `section` only on change, `protected` only when true).
    #[serde(serialize_with = "crate::edit_batch::serialize_slim_lines")]
    pub lines: Vec<crate::edit_batch::NumberedLine>,
}

/// Result of the `markdown` view: the canonical document text — the
/// version preimage — plus identity and the version token. No map, no
/// line numbers, no metrics, no byte fields; the text is uncapped and
/// carries no read markers, so `sha256(content) == version` holds by
/// construction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ReadMarkdownResult {
    /// The target's identity: the frontmatter/issue id when it has one;
    /// absent for a register entry, whose register key is its identity,
    /// and for plain Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// SHA-256 version token — the hash of `content` (the version
    /// preimage), the token a subsequent edit binds with.
    pub version: String,
    /// The canonical document text: `to_markdown()` for docs,
    /// `render_issue` for live and archived issues, the raw text for
    /// plain Markdown; frontmatter and folds included.
    pub content: String,
}

/// Result of the `version` view: the target's identity and its current
/// canonical version token — the constant-cost bare fetch, no body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ReadVersionResult {
    /// The target's identity: the frontmatter/issue id when it has one;
    /// absent for a register entry, whose register key is its identity,
    /// and for plain Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// SHA-256 version token of the target's current canonical text —
    /// the same token a version-returning view serves and the write
    /// boundary compare-and-swaps.
    pub version: String,
}

/// Result of the `commits` view: the queried issue id, the commits whose
/// messages reference it (newest first), and the walk's truncation flag —
/// the same payload the issue-links porcelain serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ReadCommitsResult {
    /// The queried issue id.
    pub id: String,
    /// Commits whose messages reference this issue, newest first.
    pub commits: Vec<crate::git_links::LinkedCommit>,
    /// True when the commit walk stopped at the configured
    /// `git_links.max_commits` bound before exhausting history —
    /// `commits` may be incomplete.
    pub truncated: bool,
}

/// Result of the `meta` view: the target's metadata, its frontmatter
/// inventory, and (for research notes) the category, merged into one
/// payload. Doc targets read the parsed doc; live issues parse the
/// issue file and re-read the raw frontmatter block, so the inventory
/// is the source-order field list either way.
///
/// The merge is not lossy: `fields` is the field inventory in source
/// order with every value YAML-serialized, so a caller reads the list
/// directly or looks a single field up by `key` (a missing key is an
/// absent entry, the `present: false` semantics). `category` is `Some`
/// only for research-note docs (the merged metadata view reports
/// absence for other types — a category is only meaningful for
/// research-notes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DocMetaResult {
    /// Frontmatter `id`; absent for a register entry, whose identity is
    /// its register key rather than an id in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Absolute file path.
    pub path: String,
    /// The declared doc type: the frontmatter `type`, or the register
    /// entry's declared type for a registered file.
    pub doc_type: String,
    /// Where the metadata lives: `frontmatter` or `register`.
    pub source: MetaSource,
    /// The display title (frontmatter `title`, first body H1, file
    /// stem).
    pub title: String,
    /// Frontmatter `status`, when present.
    pub status: Option<String>,
    /// The research-note category (`docs/research/<category>/`); absent
    /// for non-research-note docs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Every frontmatter field in key order, each value YAML-serialized
    /// (lists and maps multi-line; strings quoted when needed).
    pub fields: Vec<DocFrontmatterEntry>,
    /// SHA-256 version token of the doc's current bytes.
    pub version: String,
}

/// Where a [`DocMetaResult`]'s metadata comes from: the file's own
/// frontmatter, or the vault's `managed_paths:` register entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetaSource {
    /// The file carries its metadata in a frontmatter block.
    Frontmatter,
    /// The register entry carries the file's identity and declared type;
    /// the file has no frontmatter.
    Register,
}

/// One frontmatter field of the [`DocMetaResult`] inventory: the key and
/// its YAML-serialized value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DocFrontmatterEntry {
    /// The field name.
    pub key: String,
    /// The value, YAML-serialized.
    pub value: String,
}

/// Result of the `section` view: one section's markdown (heading +
/// content, children included), read by the shared section scanner over
/// the target's canonical text (docs, live and archived issues, plain
/// Markdown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DocSectionResult {
    /// The target's id; absent for a register entry, whose register key is
    /// its identity, and for plain Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The section markdown (heading + content, children included).
    pub content: String,
    /// SHA-256 version token of the target's canonical form.
    pub version: String,
}

/// Result of the `table` view: the first GFM table in the section,
/// header cells plus data rows (cells trimmed, escaped pipes resolved),
/// read by the shared table scanner over the target's canonical text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DocTableResult {
    /// The target's id; absent for a register entry, whose register key is
    /// its identity, and for plain Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Header cells of the first table in the section.
    pub header: Vec<String>,
    /// Data rows (header excluded), each cell count matching the
    /// header; sliced by `rows` when the call carried a range.
    pub rows: Vec<Vec<String>>,
    /// SHA-256 version token of the target's canonical form.
    pub version: String,
}

/// One heading entry of the `toc` view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DocTocEntry {
    /// Heading level (2-6; the level-1 title is never listed).
    pub level: u8,
    /// Plain-text heading title.
    pub title: String,
    /// The `#anchor` target (without the leading `#`).
    pub anchor: String,
}

/// Result of the `toc` view: the heading entries and the rendered
/// `## Table of Contents` block, exactly as the auto-TOC write toggle
/// would write it. Read-only — nothing is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DocTocResult {
    /// The doc id; absent for a register entry, whose identity is its
    /// register key rather than an id in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The heading entries in document order.
    pub entries: Vec<DocTocEntry>,
    /// The rendered TOC section block (markdown).
    pub block: String,
    /// Whether the doc already carries a `## Table of Contents`
    /// section.
    pub present: bool,
    /// Loud guidance when `present` is false: why the
    /// doc has no TOC and how to get one — the computed `block` below is
    /// insertion-ready via `edit` (round-trip stable), or the `toc`
    /// toggle can be enabled for the doc type in nask.yaml. Empty when
    /// `present` is true.
    pub note: String,
    /// SHA-256 version token of the doc's current bytes.
    pub version: String,
}

/// Result of the `links` view: the link neighborhood of one graph node
/// (docs, live and archived issues), over the vault graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DocLinksResult {
    /// The target's id; absent for a register entry, whose identity is its
    /// register key rather than an id in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The display title of the target (frontmatter → first H1 → stem
    /// for docs; the issue title for live and archived issues).
    pub title: String,
    /// Resolved node paths the node links to (deduplicated, sorted).
    pub forward: Vec<String>,
    /// Node paths (other than the node itself) that link to it
    /// (deduplicated, sorted).
    pub backlinks: Vec<String>,
    /// Whether the node has no links at all — no outbound links and no
    /// inbound links.
    pub orphans: bool,
    /// The node's own link targets that resolve to no node, as written
    /// (deduplicated, sorted).
    pub dangling: Vec<String>,
    /// SHA-256 version token of the target's canonical form.
    pub version: String,
}

/// Result of the `integrity` view: the document-level
/// link-integrity report for one file target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct DocIntegrityResult {
    /// The target's frontmatter/issue id; absent for plain Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Absolute path of the target file.
    pub path: std::path::PathBuf,
    /// Display title (frontmatter `title`, first body H1, or the stem).
    pub title: String,
    /// SHA-256 version token of the file's current bytes.
    pub version: String,
    /// Classified link occurrences (bounded, capped inventories).
    pub entries: Vec<crate::graph::LinkIntegrityEntry>,
    /// Aggregate counts.
    pub summary: crate::graph::LinkIntegritySummary,
    /// Whether the entry cap cut the report.
    pub truncated: bool,
}

/// Result of the `neighbors` view: the typed N-hop
/// neighborhood of the target, with the served depth/edge/direction
/// parameters echoed for the tool contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct NeighborsViewResult {
    /// The resolved root node.
    pub node: crate::graph::TraversalNode,
    /// The reached nodes in `(depth, path)` order (bounded).
    pub neighbors: Vec<crate::graph::TraversalHit>,
    /// Whether the hit cap truncated the result.
    pub truncated: bool,
    /// The served depth (echoed from the call).
    pub depth: usize,
    /// The served edge filter name.
    pub edge: &'static str,
    /// The served direction name.
    pub direction: &'static str,
}

/// Result of the `path` view: the shortest typed path between
/// the target and `to`, or the loud no-path result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct PathViewResult {
    /// The resolved `from` and `to` endpoint node references as given.
    pub from: String,
    /// The other endpoint reference as given.
    pub to: String,
    /// Whether a path exists.
    pub found: bool,
    /// The node chain (`from` first, `to` last); empty when no path.
    pub nodes: Vec<crate::graph::TraversalNode>,
    /// The edge types along the chain; empty when no path.
    pub edges: Vec<&'static str>,
    /// The hop count.
    pub length: usize,
    /// The loud no-path note; absent on a found path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The served edge filter name.
    pub edge: &'static str,
}

/// Errors from a [`read_view`] call.
#[derive(Debug, Error)]
pub enum ReadViewError {
    /// The target reference could not be resolved (shared with the full
    /// view's resolution).
    #[error(transparent)]
    Resolve(#[from] TargetError),
    /// The full view's numbered read failed.
    #[error(transparent)]
    Read(#[from] UnifiedReadError),
    /// A file-target view's file read failed (the target resolved but the
    /// bytes vanished or are not valid UTF-8).
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The traversal views' loud errors (depth bounds, unknown roots).
    #[error(transparent)]
    Traversal(#[from] crate::graph::TraversalError),
    /// A doc-backed view's doc resolution or read failed.
    #[error(transparent)]
    Doc(#[from] crate::doc::DocError),
    /// A live-issue `meta` read failed (resolve → parse).
    #[error(transparent)]
    Issue(#[from] crate::issue::IssueError),
    /// A section/table view's scanner failed (unmatched section path,
    /// section without a table).
    #[error(transparent)]
    Parse(#[from] crate::parse::ParseError),
    /// The wikilink graph could not be built (links view).
    #[error(transparent)]
    Graph(#[from] crate::graph::GraphError),
    /// The `commits` view's git walk failed (no repository, no HEAD, a
    /// malformed `git_links:` block).
    #[error(transparent)]
    GitLinks(#[from] crate::git_links::GitLinksError),
    /// A view-specific parameter misuse: a param outside its view, a
    /// bad data-row range, or a view aimed at a target kind it does not
    /// serve. Always loud, never a silent ignore.
    #[error("read view {view}: {message}")]
    Invalid {
        /// The view the call named.
        view: ReadView,
        /// What is wrong and what to do instead.
        message: String,
    },
}

/// The view-switched read: resolve the target once, then render the
/// requested view over the existing readers — the numbered read seam for
/// `full`, `doc::read_doc` plus the shared scanners for the structured
/// views. Each view's served target kinds are declared once in
/// [`ReadView::served_kinds`]; the kind gate rejects a target kind the
/// view does not serve loudly, naming the working alternatives.
///
/// # Errors
///
/// [`ReadViewError::Resolve`] when the reference matches no target;
/// [`ReadViewError::Read`] for full-view read failures;
/// [`ReadViewError::Doc`] / [`ReadViewError::Parse`] /
/// [`ReadViewError::Graph`] for doc-view failures;
/// [`ReadViewError::Issue`] for a live-issue `meta` read failure;
/// [`ReadViewError::GitLinks`] for a `commits` view git-walk failure;
/// [`ReadViewError::Invalid`] for per-view parameter misuse (including
/// a view aimed at a target kind it does not serve).
///
/// The version-returning views (`full`, `map`, `slice`, `meta`,
/// `section`, `table`, `toc`, `links`, `integrity`, and the
/// `file_unchanged` stub) serve the target's current token; the
/// graph-traversal views
/// (`neighbors`, `path`) and the `commits` view serve none, and the
/// `overview` payload's `version` is a graph fingerprint rather than the
/// target's content version.
pub fn read_view(
    vault: &crate::vault::Vault,
    reference: &str,
    view: ReadView,
    options: &ReadViewOptions,
) -> Result<ReadViewResult, ReadViewError> {
    read_view_inner(vault, reference, view, options, None)
}

/// [`read_view`] through a caller-supplied linked-commits cache — the
/// long-lived MCP server path, where the `commits` view reuses the
/// server's HEAD-keyed walk instead of building a fresh one per call.
/// Every other view ignores the cache; the CLI (single-shot per
/// invocation) uses [`read_view`] and its fresh-cache contract.
///
/// # Errors
///
/// The [`read_view`] errors, plus the `commits` view's git-walk errors.
pub fn read_view_cached(
    vault: &crate::vault::Vault,
    reference: &str,
    view: ReadView,
    options: &ReadViewOptions,
    linked_cache: Option<&crate::git_links::LinkedCommitsCache>,
) -> Result<ReadViewResult, ReadViewError> {
    read_view_inner(vault, reference, view, options, linked_cache)
}

#[expect(
    clippy::too_many_lines,
    reason = "one per-view router over the view catalogue; the map-first family's guards stay inline for the loud mixed-param messages"
)]
fn read_view_inner(
    vault: &crate::vault::Vault,
    reference: &str,
    view: ReadView,
    options: &ReadViewOptions,
    linked_cache: Option<&crate::git_links::LinkedCommitsCache>,
) -> Result<ReadViewResult, ReadViewError> {
    // The map-first family needs no kind gate: the numbered read serves
    // every target kind, unchanged.
    if view == ReadView::Full {
        ensure_absent(view, options.section.is_empty(), "section")?;
        ensure_absent(view, options.rows.is_none(), "rows")?;
        ensure_traversal_absent(view, options)?;
        let mut payload = read(
            vault,
            reference,
            UnifiedReadOptions {
                range: options.range,
                all: options.all,
            },
        )
        .map_err(ReadViewError::from)?;
        if options.map_free {
            payload.map.clear();
        }
        let result = ReadViewResult::Full(payload);
        // A repeated read of an unchanged body (same content
        // hash, covered span) serves the typed stub instead of the body.
        let ReadViewResult::Full(payload) = &result else {
            return Ok(result);
        };
        if let Some(stub) = read_cache_consult(
            vault,
            &payload.version,
            served_span(&payload.read),
            payload.id.clone(),
            payload.title.clone(),
            served_bytes(&payload.read),
            &crate::target::resolve(vault, reference)?,
            options.refresh,
            options.all,
        ) {
            return Ok(ReadViewResult::FileUnchanged(stub));
        }
        return Ok(result);
    }
    if view == ReadView::Map {
        ensure_absent(view, options.range.is_none(), "range")?;
        ensure_absent(view, !options.all, "all")?;
        ensure_absent(view, options.section.is_empty(), "section")?;
        ensure_absent(view, options.rows.is_none(), "rows")?;
        ensure_traversal_absent(view, options)?;
        ensure_absent(view, !options.refresh, "refresh")?;
        if options.map_free {
            return Err(ReadViewError::Invalid {
                view,
                message: "the map view serves the canonical section map by definition — \
                          drop map_free (it applies to full and slice)"
                    .to_string(),
            });
        }
        let map = map_view(vault, reference)?;
        return Ok(ReadViewResult::Map(map));
    }
    if view == ReadView::Slice {
        ensure_absent(view, options.rows.is_none(), "rows")?;
        ensure_traversal_absent(view, options)?;
        if options.section.is_empty() && options.range.is_none() {
            return Err(ReadViewError::Invalid {
                view,
                message: "the slice view needs exactly one target: section (a heading \
                          path) or range (a 1-based inclusive line range)"
                    .to_string(),
            });
        }
        if !options.section.is_empty() && options.range.is_some() {
            return Err(ReadViewError::Invalid {
                view,
                message: "the slice view takes exactly one target — section and \
                          range are mutually exclusive"
                    .to_string(),
            });
        }
        let slice = slice_view(vault, reference, options)?;
        // A covered slice of an unchanged body stubs too.
        if let Some(stub) = read_cache_consult(
            vault,
            &slice.version,
            slice.range,
            slice.id.clone(),
            slice.title.clone(),
            slice
                .lines
                .iter()
                .map(|line| line.text.len() + line.terminator.len())
                .sum(),
            &crate::target::resolve(vault, reference)?,
            options.refresh,
            options.all,
        ) {
            return Ok(ReadViewResult::FileUnchanged(stub));
        }
        return Ok(ReadViewResult::Slice(slice));
    }

    // The cooked read: the canonical document text for every target
    // kind. Stub-exempt by construction — it neither consults nor
    // stores read-cache state (only `full`/`slice` participate).
    if view == ReadView::Markdown {
        ensure_absent(view, options.range.is_none(), "range")?;
        ensure_absent(view, !options.all, "all")?;
        ensure_absent(view, options.section.is_empty(), "section")?;
        ensure_absent(view, options.rows.is_none(), "rows")?;
        ensure_traversal_absent(view, options)?;
        ensure_absent(view, !options.refresh, "refresh")?;
        ensure_absent(view, !options.map_free, "map_free")?;
        let target = crate::target::resolve(vault, reference)?;
        return markdown_view(vault, &target).map(ReadViewResult::Markdown);
    }

    // The bare version-token fetch: constant cost, no body, for every
    // target kind. Metadata-class — never a stub.
    if view == ReadView::Version {
        ensure_absent(view, options.range.is_none(), "range")?;
        ensure_absent(view, !options.all, "all")?;
        ensure_absent(view, options.section.is_empty(), "section")?;
        ensure_absent(view, options.rows.is_none(), "rows")?;
        ensure_traversal_absent(view, options)?;
        ensure_absent(view, !options.refresh, "refresh")?;
        ensure_absent(view, !options.map_free, "map_free")?;
        let target = crate::target::resolve(vault, reference)?;
        return version_view(vault, &target).map(ReadViewResult::Version);
    }

    // The structured views: resolve for the kind gate, then render
    // (`meta` additionally serves live issues; each view's served kinds
    // are declared in `ReadView::served_kinds`). The integrity view is
    // FILE-scoped (docs, issues, plain Markdown) — it resolves its own
    // target before the gate.
    if view == ReadView::Integrity {
        ensure_absent(view, options.range.is_none(), "range")?;
        ensure_absent(view, !options.all, "all")?;
        ensure_absent(view, options.section.is_empty(), "section")?;
        ensure_absent(view, options.rows.is_none(), "rows")?;
        ensure_traversal_absent(view, options)?;
        ensure_absent(view, !options.refresh, "refresh")?;
        ensure_absent(view, !options.map_free, "map_free")?;
        return Ok(ReadViewResult::Integrity(integrity_view(vault, reference)?));
    }
    if view == ReadView::Neighbors {
        return Ok(ReadViewResult::Neighbors(traversal_neighbors_view(
            vault, reference, options,
        )?));
    }
    if view == ReadView::Path {
        return Ok(ReadViewResult::Path(traversal_path_view(
            vault, reference, options,
        )?));
    }
    // The `overview` view is WHOLE-VAULT: every per-doc
    // parameter is rejected loudly, the target reference is unused (the
    // overview never resolves it — an unbounded target name still
    // serves the vault summary), and the payload is the deterministic
    // `vault_overview` report.
    if view == ReadView::Overview {
        ensure_absent(view, options.range.is_none(), "range")?;
        ensure_absent(view, !options.all, "all")?;
        ensure_absent(view, options.section.is_empty(), "section")?;
        ensure_absent(view, options.rows.is_none(), "rows")?;
        ensure_traversal_absent(view, options)?;
        ensure_absent(view, !options.refresh, "refresh")?;
        ensure_absent(view, !options.map_free, "map_free")?;
        return crate::graph::vault_overview(vault)
            .map(ReadViewResult::Overview)
            .map_err(ReadViewError::from);
    }
    // The commits view is ISSUE-scoped (its own kind gate inside the
    // resolver), so it lands before the doc-only gate below.
    if view == ReadView::Commits {
        ensure_absent(view, options.range.is_none(), "range")?;
        ensure_absent(view, !options.all, "all")?;
        ensure_absent(view, options.section.is_empty(), "section")?;
        ensure_absent(view, options.rows.is_none(), "rows")?;
        ensure_traversal_absent(view, options)?;
        ensure_absent(view, !options.refresh, "refresh")?;
        ensure_absent(view, !options.map_free, "map_free")?;
        return commits_view(vault, reference, linked_cache).map(ReadViewResult::Commits);
    }
    let target = crate::target::resolve(vault, reference)?;
    let kind = target.kind();
    // The per-view kind gate, driven by the ONE per-view kind
    // declaration (`ReadView::served_kinds`): kind-blind views never
    // reach this branch, `section`/`table` serve every kind, and the
    // kind-limited views refuse with their own recorded reason.
    if let Some(served) = view.served_kinds()
        && !served.contains(&kind)
    {
        return Err(ReadViewError::Invalid {
            view,
            message: doc_scope_rejection(view, kind, reference),
        });
    }
    match view {
        ReadView::Full
        | ReadView::Map
        | ReadView::Slice
        | ReadView::Markdown
        | ReadView::Version
        | ReadView::Integrity
        | ReadView::Neighbors
        | ReadView::Path
        | ReadView::Overview
        | ReadView::Commits => {
            unreachable!("handled before the doc-only kind gate")
        }
        ReadView::Meta => {
            ensure_absent(view, options.range.is_none(), "range")?;
            ensure_absent(view, !options.all, "all")?;
            ensure_absent(view, options.section.is_empty(), "section")?;
            ensure_absent(view, options.rows.is_none(), "rows")?;
            ensure_traversal_absent(view, options)?;
            ensure_absent(view, !options.refresh, "refresh")?;
            ensure_absent(view, !options.map_free, "map_free")?;
            meta_view(vault, &target).map(ReadViewResult::Meta)
        }
        ReadView::Section => {
            ensure_absent(view, options.range.is_none(), "range")?;
            ensure_absent(view, !options.all, "all")?;
            ensure_absent(view, options.rows.is_none(), "rows")?;
            ensure_traversal_absent(view, options)?;
            ensure_absent(view, !options.refresh, "refresh")?;
            ensure_absent(view, !options.map_free, "map_free")?;
            section_view(vault, &target, &options.section).map(ReadViewResult::Section)
        }
        ReadView::Table => {
            ensure_absent(view, options.range.is_none(), "range")?;
            ensure_absent(view, !options.all, "all")?;
            ensure_traversal_absent(view, options)?;
            ensure_absent(view, !options.refresh, "refresh")?;
            ensure_absent(view, !options.map_free, "map_free")?;
            table_view(vault, &target, &options.section, options.rows).map(ReadViewResult::Table)
        }
        ReadView::Toc => {
            ensure_absent(view, options.range.is_none(), "range")?;
            ensure_absent(view, !options.all, "all")?;
            ensure_absent(view, options.section.is_empty(), "section")?;
            ensure_absent(view, options.rows.is_none(), "rows")?;
            ensure_traversal_absent(view, options)?;
            ensure_absent(view, !options.refresh, "refresh")?;
            ensure_absent(view, !options.map_free, "map_free")?;
            toc_view(vault, &target).map(ReadViewResult::Toc)
        }
        ReadView::Links => {
            ensure_absent(view, options.range.is_none(), "range")?;
            ensure_absent(view, !options.all, "all")?;
            ensure_absent(view, options.section.is_empty(), "section")?;
            ensure_absent(view, options.rows.is_none(), "rows")?;
            ensure_traversal_absent(view, options)?;
            ensure_absent(view, !options.refresh, "refresh")?;
            ensure_absent(view, !options.map_free, "map_free")?;
            links_view(vault, &target).map(ReadViewResult::Links)
        }
    }
}

/// Reject the graph-traversal quartet (`depth`/`edge`/`direction`/`to`)
/// on a view that does not traverse: those parameters belong to
/// `neighbors`/`path`, and every other view rejects them loudly like any
/// other wrong-view parameter — never a silent ignore.
fn ensure_traversal_absent(view: ReadView, options: &ReadViewOptions) -> Result<(), ReadViewError> {
    ensure_absent(view, options.depth.is_none(), "depth")?;
    ensure_absent(view, options.edge.is_none(), "edge")?;
    ensure_absent(view, options.direction.is_none(), "direction")?;
    ensure_absent(view, options.to.is_none(), "to")
}

/// Reject a parameter that does not belong to the view (`present` must
/// be `false` for the param to be absent).
fn ensure_absent(view: ReadView, absent: bool, param: &str) -> Result<(), ReadViewError> {
    if absent {
        return Ok(());
    }
    Err(ReadViewError::Invalid {
        view,
        message: format!(
            "the {param} parameter does not apply to this view — each view's \
             description lists the parameters it accepts"
        ),
    })
}

/// The loud rejection for a structured view aimed at an unsupported
/// target kind: names the view's target scope and the working
/// alternatives, so the gate teaches the way through instead of ending
/// the conversation.
/// The `commits` view: the git commits linked to an issue by
/// commit-message references — the same resolver, cache, and truncation
/// flag the issue-links porcelain serves. The reference resolves first,
/// so an unknown reference rejects with the shared resolve error and the
/// payload carries the canonical issue id.
fn commits_view(
    vault: &crate::vault::Vault,
    reference: &str,
    cache: Option<&crate::git_links::LinkedCommitsCache>,
) -> Result<ReadCommitsResult, ReadViewError> {
    let target = crate::target::resolve(vault, reference)?;
    if !matches!(
        target.kind(),
        TargetKind::LiveIssue | TargetKind::ArchivedIssue
    ) {
        let kind = target.kind();
        return Err(ReadViewError::Invalid {
            view: ReadView::Commits,
            message: format!(
                "the commits view reads an issue's linked git commits; {reference} resolves \
                 to {kind:?} — pass an issue id"
            ),
        });
    }
    let id = target.identifier().unwrap_or(reference).to_string();
    let (commits, truncated) = match cache {
        Some(cache) => crate::git_links::capture_linked_commits_cached(vault, &id, cache)?,
        None => crate::git_links::capture_linked_commits(vault, &id)?,
    };
    Ok(ReadCommitsResult {
        id,
        commits,
        truncated,
    })
}

/// The kind refusal for a view that does not serve the resolved target
/// kind (`meta` serves doc and live issues; `toc` is doc-only; `links`
/// serves the graph's node kinds). `toc` states the boundary and its
/// reason only: the auto-TOC facility is doc-type machinery, and no other
/// view substitutes for it — never a map pointer or a menu. The `links`
/// refusal states the node space and the served entity kinds: the graph
/// holds one node per Markdown file under `docs/` and `issues/` plus
/// files declared in the `managed_paths:` register, while the view serves
/// imported docs, live issues, and archived issues.
fn doc_scope_rejection(view: ReadView, kind: TargetKind, reference: &str) -> String {
    match view {
        ReadView::Meta => {
            let alternatives = match kind {
                TargetKind::LiveIssue => {
                    "for issue targets use a list query, read with all: true, or the CLI \
                     issue show"
                }
                TargetKind::ArchivedIssue => {
                    "for archived issues use read with all: true or the CLI issue show"
                }
                _ => "the full view reads any target",
            };
            format!(
                "the meta view serves doc and live issue targets; the resolved target kind is \
                 {kind:?} — {alternatives}"
            )
        }
        ReadView::Links => format!(
            "the links view serves the vault's link graph — one node per Markdown file under \
             docs/ and issues/ plus files declared in the managed_paths register, with \
             archived records hydrated as nodes; the view serves imported docs, live issues, \
             and archived issues, so {reference}, plain Markdown, is outside the served node \
             kinds and has no link neighborhood"
        ),
        _ => "the toc view serves doc targets only — the auto ## Table of Contents facility \
              is doc-type machinery (per-type doc_sections: toggles), and a non-doc target \
              has no auto-TOC subject"
            .to_string(),
    }
}

/// Render the `meta` view: doc or live-issue metadata + the merged
/// frontmatter inventory + the research-note category. The category
/// read does NOT error on non-research-notes (the merged metadata view
/// reports absence) — a research-note's category value comes from the
/// frontmatter field, exactly what the retired category read returned.
/// The caller passes the already-resolved target, so the kind branch
/// rides the gate's resolution instead of resolving the reference a
/// second time.
///
/// A registered target reports `source: register`: its declared type is
/// the register entry's, it has no frontmatter id, and its field
/// inventory is empty. The view never presents a register entry as a
/// frontmatter document.
fn meta_view(vault: &crate::vault::Vault, target: &Target) -> Result<DocMetaResult, ReadViewError> {
    if let Target::LiveIssue { path, .. } = target {
        return issue_meta_view(path);
    }
    if target.protection_context(vault).is_registered() {
        let doc = crate::doc::read_doc_at(target.path())?;
        return Ok(DocMetaResult {
            id: crate::doc::reported_id(vault, &doc),
            path: doc.path.display().to_string(),
            doc_type: crate::doc::reported_type(vault, &doc),
            title: crate::doc::display_title(&doc),
            status: None,
            category: None,
            fields: Vec::new(),
            version: doc.version(),
            source: MetaSource::Register,
        });
    }
    let doc = crate::doc::read_doc_at(target.path())?;
    let doc_type = crate::doc::reported_type(vault, &doc);
    let category = if doc_type == "research-note" {
        doc.field_str("category")
            .filter(|value| !value.trim().is_empty())
    } else {
        None
    };
    let fields = doc.doc.frontmatter.as_ref().map_or_default(|frontmatter| {
        frontmatter
            .iter()
            .map(|(key, value)| DocFrontmatterEntry {
                key: crate::parse::render_frontmatter_value(key),
                value: crate::parse::render_frontmatter_value(value),
            })
            .collect()
    });
    Ok(DocMetaResult {
        id: crate::doc::reported_id(vault, &doc),
        path: doc.path.display().to_string(),
        doc_type,
        source: MetaSource::Frontmatter,
        title: crate::doc::display_title(&doc),
        status: doc.field_str("status"),
        category,
        fields,
        version: doc.version(),
    })
}

/// Render the `meta` view for a live issue: the identity and metadata
/// fields plus the raw frontmatter inventory re-read from the source
/// block (every field in source order, custom fields included — the doc
/// `meta` parity). The version token is the issue's canonical-render
/// hash, the same token the write boundary CASes.
fn issue_meta_view(path: &std::path::Path) -> Result<DocMetaResult, ReadViewError> {
    let text = std::fs::read_to_string(path)?;
    let issue = crate::issue::parse_issue(&path.display().to_string(), &text)?;
    let fields = issue_frontmatter_fields(&text)?;
    let version = issue.version();
    Ok(DocMetaResult {
        id: Some(issue.id),
        path: path.display().to_string(),
        doc_type: issue.r#type,
        source: MetaSource::Frontmatter,
        title: issue.title,
        status: Some(issue.status.to_string()),
        category: None,
        fields,
        version,
    })
}

/// The raw frontmatter inventory of an issue's source text: every field
/// in source order, each value YAML-serialized exactly like the
/// doc-side inventory. The issue parse has already validated these
/// bytes, so the re-parse cannot fail for a well-formed file — a
/// malformed one still fails loudly.
fn issue_frontmatter_fields(text: &str) -> Result<Vec<DocFrontmatterEntry>, ReadViewError> {
    let (frontmatter, _) = crate::parse::split_frontmatter_raw(text)?;
    let mapping = match frontmatter {
        Some(yaml) => serde_yaml::from_str::<serde_yaml::Mapping>(yaml)
            .map_err(crate::parse::ParseError::from)?,
        None => serde_yaml::Mapping::new(),
    };
    Ok(mapping
        .iter()
        .map(|(key, value)| DocFrontmatterEntry {
            key: crate::parse::render_frontmatter_value(key),
            value: crate::parse::render_frontmatter_value(value),
        })
        .collect())
}

/// The canonical text an address-resolution view scans, plus its
/// identity and version: the parsed body for a doc, the rendered issue
/// for a live or archived issue, the raw text for plain Markdown — ONE
/// resolution shared by `section` and `table` (the three-way match
/// `markdown_view` already uses), never a per-kind copy.
struct CanonicalText {
    /// The target's id; `None` for a register entry, whose register key is
    /// its identity, and for plain Markdown.
    id: Option<String>,
    /// The canonical text the heading path addresses.
    text: String,
    /// SHA-256 version token of the target's canonical form.
    version: String,
}

/// Resolve the canonical text of a resolved target (docs: the parsed
/// body; live and archived issues: the rendered issue; plain Markdown:
/// the raw text).
fn canonical_text(
    vault: &crate::vault::Vault,
    target: &Target,
) -> Result<CanonicalText, ReadViewError> {
    match target.kind() {
        TargetKind::ImportedDoc => {
            let doc = crate::doc::read_doc_at(target.path())?;
            Ok(CanonicalText {
                id: crate::doc::reported_id(vault, &doc),
                text: doc.doc.body.clone(),
                version: doc.version(),
            })
        }
        TargetKind::LiveIssue | TargetKind::ArchivedIssue => {
            let issue = read_target_issue(vault, target)?;
            Ok(CanonicalText {
                id: Some(issue.id.clone()),
                text: crate::issue::render_issue(&issue),
                version: issue.version(),
            })
        }
        TargetKind::PlainMarkdown => {
            let text = std::fs::read_to_string(target.path())?;
            let version = crate::edit_batch::version_for(&text);
            Ok(CanonicalText {
                id: None,
                text,
                version,
            })
        }
    }
}

/// Render the `section` view over the shared section scanner (empty
/// paths and unmatched paths error there — the retired contract). The
/// scanner runs over the target's canonical text, so docs (the parsed
/// body), live and archived issues (the rendered issue), and plain
/// Markdown all serve. A path reaching into the managed `## Comments`
/// span refuses before not-found resolution — the read form of the span
/// door, the boundary with one door (`comments` op `show`) — on the
/// kinds that own a managed span.
fn section_view(
    vault: &crate::vault::Vault,
    target: &Target,
    section: &[String],
) -> Result<DocSectionResult, ReadViewError> {
    let canonical = canonical_text(vault, target)?;
    let path: Vec<&str> = section.iter().map(String::as_str).collect();
    let content = crate::edit_ops::section_read(
        &canonical.text,
        &path,
        crate::edit_ops::SpanOwnership::for_context(target.protection_context(vault)),
    )?;
    Ok(DocSectionResult {
        id: canonical.id,
        content,
        version: canonical.version,
    })
}

/// Render the `table` view over the shared table scanner, then slice
/// the data rows when the call carried a range (1-based, inclusive,
/// below the header; `hi` past the last row clamps, `lo` beyond the
/// rows is an out-of-bounds error naming the count). The scanner runs
/// over the target's canonical text (one resolution, shared with
/// `section`), and the span door refuses before not-found resolution on
/// the kinds that own a managed span.
fn table_view(
    vault: &crate::vault::Vault,
    target: &Target,
    section: &[String],
    rows: Option<(usize, usize)>,
) -> Result<DocTableResult, ReadViewError> {
    let canonical = canonical_text(vault, target)?;
    let path: Vec<&str> = section.iter().map(String::as_str).collect();
    let all = crate::edit_ops::table_rows(
        &canonical.text,
        &path,
        crate::edit_ops::SpanOwnership::for_context(target.protection_context(vault)),
    )?;
    let mut iterator = all.into_iter();
    let header = iterator.next().unwrap_or_default();
    let data: Vec<Vec<String>> = iterator.collect();
    let sliced = match rows {
        None => data,
        Some((lo, hi)) => {
            if lo == 0 || hi < lo {
                return Err(ReadViewError::Invalid {
                    view: ReadView::Table,
                    message: format!(
                        "invalid data-row range [{lo}, {hi}] — expected 1-based inclusive \
                         [lo, hi] with lo <= hi"
                    ),
                });
            }
            if lo > data.len() {
                return Err(ReadViewError::Invalid {
                    view: ReadView::Table,
                    message: format!(
                        "data-row range [{lo}, {hi}] exceeds the {} data rows of the \
                         section's table",
                        data.len()
                    ),
                });
            }
            let hi = hi.min(data.len());
            data.into_iter().skip(lo - 1).take(hi - (lo - 1)).collect()
        }
    };
    Ok(DocTableResult {
        id: canonical.id,
        header,
        rows: sliced,
        version: canonical.version,
    })
}

/// Render the `toc` view over the heading readers (entries, rendered
/// block, presence — the retired computation, unchanged). The reported
/// type is the register entry's declared one for a registered doc, so the
/// note never names a type the file does not carry.
fn toc_view(vault: &crate::vault::Vault, target: &Target) -> Result<DocTocResult, ReadViewError> {
    let doc = crate::doc::read_doc_at(target.path())?;
    let body = &doc.doc.body;
    let entries = crate::heading::toc_entries(body);
    let present = crate::parse::flat_headings(body).iter().any(|heading| {
        heading.level == 2
            && heading
                .title
                .eq_ignore_ascii_case(crate::heading::TOC_HEADING)
    });
    Ok(DocTocResult {
        id: crate::doc::reported_id(vault, &doc),
        entries: entries
            .into_iter()
            .map(|entry| DocTocEntry {
                level: entry.level,
                title: entry.title,
                anchor: entry.anchor,
            })
            .collect(),
        block: crate::heading::render_toc(body),
        present,
        // A doc without a TOC gets a loud, agent-actionable explanation
        // instead of a bare `present: false`. The note text
        // lives ONCE in `heading::toc_missing_note` — both
        // this view and the CLI `doc toc` porcelain use it.
        note: if present {
            String::new()
        } else {
            crate::heading::toc_missing_note(&crate::doc::reported_type(vault, &doc))
        },
        version: doc.version(),
    })
}

/// Render the `links` view over the vault graph (the retired graph-view
/// computation, unchanged; node paths are vault-relative). The graph
/// comes from the version-keyed cache — a read surface, so
/// the policy-governed cached build serves it. The node key is
/// kind-generalized ([`path_key`] for live files,
/// [`crate::graph::archived_node_path`] for archived records) and the
/// version token is the kind's own canonical token (the three-way match
/// `markdown_view` uses), so live and archived issues serve their link
/// neighborhood too.
fn links_view(
    vault: &crate::vault::Vault,
    target: &Target,
) -> Result<DocLinksResult, ReadViewError> {
    let cached = crate::graph::build_vault_graph_cached(vault)?;
    let graph = cached.graph;
    match target.kind() {
        TargetKind::ArchivedIssue => {
            let issue = read_target_issue(vault, target)?;
            let path = crate::graph::archived_node_path(vault, &issue.id);
            Ok(DocLinksResult {
                id: Some(issue.id.clone()),
                title: issue.title.clone(),
                forward: graph.forward_links(&path),
                backlinks: graph.backlinks(&path),
                orphans: graph.is_orphan(&path),
                dangling: graph.dangling_links(&path),
                version: issue.version(),
            })
        }
        TargetKind::LiveIssue => {
            let issue = read_target_issue(vault, target)?;
            let path = path_key(vault, target.path());
            Ok(DocLinksResult {
                id: Some(issue.id.clone()),
                title: issue.title.clone(),
                forward: graph.forward_links(&path),
                backlinks: graph.backlinks(&path),
                orphans: graph.is_orphan(&path),
                dangling: graph.dangling_links(&path),
                version: issue.version(),
            })
        }
        _ => {
            let doc = crate::doc::read_doc_at(target.path())?;
            let path = path_key(vault, &doc.path);
            Ok(DocLinksResult {
                id: crate::doc::reported_id(vault, &doc),
                title: crate::doc::display_title(&doc),
                forward: graph.forward_links(&path),
                backlinks: graph.backlinks(&path),
                orphans: graph.is_orphan(&path),
                dangling: graph.dangling_links(&path),
                version: doc.version(),
            })
        }
    }
}

/// The graph node key of a resolved target: the vault-relative path, or
/// the archived pseudo path (`<issues-root>/.archive/closed.jsonl#<id>`,
/// config-derived).
fn traversal_node_key(
    vault: &crate::vault::Vault,
    reference: &str,
) -> Result<(String, Option<String>), ReadViewError> {
    let target = crate::target::resolve(vault, reference)?;
    let key = match &target {
        crate::target::Target::ArchivedIssue { id, .. } => {
            crate::graph::archived_node_path(vault, id)
        }
        _ => path_key(vault, target.path()),
    };
    Ok((key, target.identifier().map(str::to_string)))
}

/// The vault-relative path key (`/`-normalized).
fn path_key(vault: &crate::vault::Vault, path: &std::path::Path) -> String {
    path.strip_prefix(&vault.root)
        .unwrap_or(path)
        .display()
        .to_string()
        .replace('\\', "/")
}

/// Parse the edge filter, default `all`, loud on unknown values.
fn parse_traversal_edge(
    view: ReadView,
    value: Option<&str>,
) -> Result<crate::graph::TraversalEdge, ReadViewError> {
    match value {
        None => Ok(crate::graph::TraversalEdge::All),
        Some(name) => {
            crate::graph::TraversalEdge::parse(name).ok_or_else(|| ReadViewError::Invalid {
                view,
                message: format!(
                    "unknown edge filter {name} — valid: all, wikilink, related, supersedes, \
                     blocked_by, blocks"
                ),
            })
        }
    }
}

/// Parse the direction, default `both`, loud on unknown values.
fn parse_traversal_direction(
    view: ReadView,
    value: Option<&str>,
) -> Result<crate::graph::TraversalDirection, ReadViewError> {
    match value {
        None => Ok(crate::graph::TraversalDirection::Both),
        Some(name) => {
            crate::graph::TraversalDirection::parse(name).ok_or_else(|| ReadViewError::Invalid {
                view,
                message: format!("unknown direction {name} — valid: both, in, out"),
            })
        }
    }
}

/// Render the `neighbors` view: resolve the target to its
/// graph node, then walk the typed N-hop neighborhood through the
/// versioned graph cache. Depth lands in `1..=3` (loud), edge and
/// direction parse loudly.
fn traversal_neighbors_view(
    vault: &crate::vault::Vault,
    reference: &str,
    options: &ReadViewOptions,
) -> Result<NeighborsViewResult, ReadViewError> {
    ensure_absent(ReadView::Neighbors, options.range.is_none(), "range")?;
    ensure_absent(ReadView::Neighbors, !options.all, "all")?;
    ensure_absent(ReadView::Neighbors, options.section.is_empty(), "section")?;
    ensure_absent(ReadView::Neighbors, options.rows.is_none(), "rows")?;
    ensure_absent(ReadView::Neighbors, options.to.is_none(), "to")?;
    ensure_absent(ReadView::Neighbors, !options.refresh, "refresh")?;
    ensure_absent(ReadView::Neighbors, !options.map_free, "map_free")?;
    let depth = options.depth.unwrap_or(1);
    let edge = parse_traversal_edge(ReadView::Neighbors, options.edge.as_deref())?;
    let direction = parse_traversal_direction(ReadView::Neighbors, options.direction.as_deref())?;
    let (key, _) = traversal_node_key(vault, reference)?;
    let cached = crate::graph::build_vault_graph_cached(vault)?;
    let result = cached.neighbors(
        &key,
        &crate::graph::TraversalOptions {
            depth,
            edge,
            direction,
        },
    )?;
    Ok(NeighborsViewResult {
        node: result.node,
        neighbors: result.neighbors,
        truncated: result.truncated,
        depth,
        edge: edge.as_str(),
        direction: direction.as_str(),
    })
}

/// Render the `path` view: resolve both endpoints, then find
/// the deterministic shortest typed path through the versioned graph
/// cache. A missing `to` endpoint rejects loudly.
fn traversal_path_view(
    vault: &crate::vault::Vault,
    reference: &str,
    options: &ReadViewOptions,
) -> Result<PathViewResult, ReadViewError> {
    ensure_absent(ReadView::Path, options.range.is_none(), "range")?;
    ensure_absent(ReadView::Path, !options.all, "all")?;
    ensure_absent(ReadView::Path, options.section.is_empty(), "section")?;
    ensure_absent(ReadView::Path, options.rows.is_none(), "rows")?;
    ensure_absent(ReadView::Path, options.depth.is_none(), "depth")?;
    ensure_absent(ReadView::Path, options.direction.is_none(), "direction")?;
    ensure_absent(ReadView::Path, !options.refresh, "refresh")?;
    ensure_absent(ReadView::Path, !options.map_free, "map_free")?;
    let Some(to) = options.to.as_deref().map(str::to_string) else {
        return Err(ReadViewError::Invalid {
            view: ReadView::Path,
            message: "the path view needs the other endpoint: to (any resolvable target reference)"
                .to_string(),
        });
    };
    let edge = parse_traversal_edge(ReadView::Path, options.edge.as_deref())?;
    let (from_key, _) = traversal_node_key(vault, reference)?;
    let (to_key, _) = traversal_node_key(vault, &to)?;
    let cached = crate::graph::build_vault_graph_cached(vault)?;
    let result = cached.path(&from_key, &to_key, edge)?;
    Ok(PathViewResult {
        from: reference.to_string(),
        to,
        found: result.found,
        nodes: result.nodes,
        edges: result.edges,
        length: result.length,
        note: result.note,
        edge: edge.as_str(),
    })
}

/// Render the `integrity` view: the document-level link
/// integrity for one FILE target — doc, issue, or plain Markdown. The
/// file's raw bytes are read once (the version token is computed over
/// exactly those bytes, binding like any read), then the vault-wide
/// integrity report narrows to this file's entries. Archived issues
/// reject loudly: their body's links are frozen append-only history.
fn integrity_view(
    vault: &crate::vault::Vault,
    reference: &str,
) -> Result<DocIntegrityResult, ReadViewError> {
    let target = crate::target::resolve(vault, reference)?;
    if target.kind() == TargetKind::ArchivedIssue {
        return Err(ReadViewError::Invalid {
            view: ReadView::Integrity,
            message: "the integrity view applies to file targets (doc, issue, plain \
                      Markdown); an archived issue has no file to read — its body \
                      links are frozen append-only history"
                .to_string(),
        });
    }
    let path = target.path().to_path_buf();
    let text = std::fs::read_to_string(&path)?;
    let relative = path_key(vault, &path);
    let report = crate::graph::link_integrity(vault, Some(&relative))?;
    Ok(DocIntegrityResult {
        id: target
            .identifier()
            .map(str::to_string)
            .or_else(|| crate::graph::node_id(&text)),
        path,
        title: crate::graph::node_title(&relative, &text),
        version: crate::edit_batch::version_for(&text),
        entries: report.entries,
        summary: report.summary,
        truncated: report.truncated,
    })
}

/// The unified edit: build the snapshot for the target, translate each
/// operation into the batch model, and apply it through the protected
/// range machinery.
///
/// With `dry_run` the batch is validated without writing and the
/// resulting text is the finalised candidate a write would persist
/// (target-kind preparation included): the payload's delta warnings are
/// the same artifact findings an apply reports, and under
/// `conformance.writes: block` a newly introduced finding refuses the
/// simulation as it refuses the write. The reported `version` stays the
/// pre-edit snapshot token. Without `dry_run` the batch persists through
/// the target's canonical write seam (`apply_batch_to_target`), which
/// re-reads the bytes under the target lock (a concurrent writer
/// surfaces as a stale version).
///
/// Every operation is classified before any write: on a
/// failing batch the error is [`UnifiedEditError::Rejected`] carrying
/// one verdict per input operation in input order — failures name their
/// reason and a recovery suggestion — and nothing is written.
///
/// # Errors
///
/// [`UnifiedEditError::Resolve`] / [`UnifiedEditError::Snapshot`] for
/// target failures; [`UnifiedEditError::Rejected`] for stale versions,
/// malformed operations, bad ranges, overlaps, protected content, or
/// payload limits; [`UnifiedEditError::Batch`] for whole-batch output
/// and persistence failures.
pub fn edit(
    vault: &crate::vault::Vault,
    request: &UnifiedEditRequest,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    let resolved = crate::target::resolve(vault, &request.target);
    // The telemetry doc_type is the bounded target-kind token; an
    // unresolvable target has none and reports `unknown`.
    let doc_type = resolved
        .as_ref()
        .map_or("unknown", |target| target.kind().wire_name());
    let outcome = match resolved {
        Ok(target) => {
            let snapshot = Snapshot::read(vault, &target)?;
            edit_with_snapshot(vault, &snapshot, request)
                .map_err(|error| error.with_rejection_version(snapshot.version()))
        }
        Err(error) => Err(error.into()),
    };
    // One bounded local telemetry event per edit call —
    // success classifies the match, rejection is the explicit
    // `match_kind: "none"` outcome; a typed precondition rejection
    // carries its bounded class (the telemetry feed).
    match &outcome {
        Ok(result) => {
            let _ = crate::telemetry::edit_outcome("edit", result);
        }
        Err(error) => {
            if let UnifiedEditError::Precondition(precondition) = error {
                let _ = crate::telemetry::edit_outcome_precondition("edit", doc_type, precondition);
            } else {
                let _ = crate::telemetry::edit_outcome_rejected("edit", doc_type);
            }
        }
    }
    outcome
}

/// The snapshot-bound tail of [`edit`] (split so the rejection envelope
/// can be stamped with the pre-edit version without re-resolving).
fn edit_with_snapshot(
    vault: &crate::vault::Vault,
    snapshot: &Snapshot,
    request: &UnifiedEditRequest,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    // Coordinate splices are a mandatory guard class: an
    // absent token is the typed `precondition_required` whole-batch
    // outcome through the ONE policy seam — never a transport error.
    crate::mutation::check(
        snapshot.version(),
        Some(&request.version),
        &snapshot.recovery_target(),
    )?;
    let batch = build_batch(snapshot, request)?;
    let advisories = replace_separator_warnings(snapshot, request);
    let source_path = crate::graph::vault_relative_path(vault, snapshot.path());
    if request.dry_run {
        let rules = crate::lint::vault_markdown_rules(vault);
        let mode = vault.conformance_writes_mode().map_err(|error| {
            UnifiedEditError::Batch(crate::edit_batch::EditBatchError::Persist(
                error.to_string(),
            ))
        })?;
        let mut batch_result = crate::edit_batch::apply_batch_with_rules(
            snapshot,
            &batch,
            &rules,
            mode,
            &source_path,
        )?;
        // A changed simulation mirrors apply's target-kind finalisation and
        // artifact gate on the finalised candidate, so the reported text
        // and delta warnings are the artifact a write would persist. An
        // unchanged batch returns before finalisation, as apply does.
        if batch_result.changed {
            let finalised = match snapshot.target() {
                Target::ArchivedIssue { id, .. } => {
                    let record = crate::archive::read_archived(vault, id)
                        .map_err(|error| {
                            UnifiedEditError::Batch(crate::edit_batch::EditBatchError::Snapshot(
                                error.to_string(),
                            ))
                        })?
                        .ok_or_else(|| {
                            UnifiedEditError::Batch(crate::edit_batch::EditBatchError::Snapshot(
                                format!("archived issue {id} not found in the archive"),
                            ))
                        })?;
                    crate::edit_batch::finalise_archived_artifact(
                        vault,
                        snapshot,
                        &record,
                        &batch_result,
                        &rules,
                        mode,
                        &source_path,
                    )?
                    .artifact
                }
                _ => crate::edit_batch::finalise_batch_artifact(
                    vault,
                    snapshot,
                    &batch_result,
                    &rules,
                    mode,
                    &source_path,
                )?,
            };
            batch_result.text = finalised.text;
            batch_result.warnings = finalised.warnings;
            batch_result.history_entry = finalised.history_entry;
        }
        let mut result: UnifiedEditResult = batch_result.into();
        result.dry_run = true;
        result.version = snapshot.version().to_string();
        result.target_display_path = Some(source_path.clone());
        result = result.with_edit_verification(
            vault,
            &source_path,
            snapshot.text(),
            crate::edit_ops::SpanOwnership::for_context(snapshot.protection_context()),
        );
        result.advisories.extend(advisories);
        return Ok(result.apply_text_policy(request.include_text));
    }
    let mut result = <UnifiedEditResult as From<crate::edit_batch::BatchResult>>::from(
        apply_batch_to_target(vault, snapshot, &batch)?,
    );
    result.target_display_path = Some(source_path.clone());
    let mut result = result
        .with_edit_verification(
            vault,
            &source_path,
            snapshot.text(),
            crate::edit_ops::SpanOwnership::for_context(snapshot.protection_context()),
        )
        .apply_text_policy(request.include_text);
    // The delta warnings ride the payload from the batch's artifact
    // gates; the separator-shape advisories append after them.
    result.advisories.extend(advisories);
    Ok(result)
}

/// Loud advisories for a validated batch: a
/// line-range `replace` splice writes its payload EXACTLY as supplied.
/// The advisory fires only when the payload really changes the line
/// STRUCTURE of the target — its newline count or its termination class
/// differs from the selected range's — so a byte-exact no-op and a
/// same-structure content replacement stay quiet (review residual a).
/// The named class is the separator drop (the payload's last line joins
/// the following line; a following blank separator is consumed) or the
/// separator add (a range ending unterminated gains a terminator), each
/// with the REAL shift of the content after the range: the newline-count
/// delta, not a line-count delta that overstates the drop class by one
/// (review residual b). A range ending unterminated ends the document
/// (there is no following line), so the add class reports the document's
/// line-count delta instead. `update` never warns — it preserves the
/// range's termination.
fn replace_separator_warnings(snapshot: &Snapshot, request: &UnifiedEditRequest) -> Vec<String> {
    let mut warnings = Vec::new();
    let text = snapshot.text();
    for (index, op) in request.operations.iter().enumerate() {
        if op.kind != UnifiedEditKind::Replace {
            continue;
        }
        let Some((lo, hi)) = op.range else {
            continue;
        };
        let lines = snapshot.lines();
        if lo == 0 || hi < lo || hi > lines.len() {
            continue;
        }
        let start = lines[lo - 1].start;
        let end = lines[hi - 1].end;
        let selected = &text[start..end];
        // A byte-exact no-op changes nothing: no advisory.
        if op.text == selected {
            continue;
        }
        let selected_terminated = selected.ends_with('\n');
        let payload_terminated = op.text.ends_with('\n');
        let selected_newlines = selected.matches('\n').count();
        let payload_newlines = op.text.matches('\n').count();
        // A pure content swap (same newline count, same termination
        // class) leaves every following line in place.
        if selected_newlines == payload_newlines && selected_terminated == payload_terminated {
            continue;
        }
        let note = if selected_terminated && !payload_terminated {
            let followed_by_blank =
                text[end..].starts_with('\n') || text[end..].starts_with("\r\n");
            if followed_by_blank {
                "drops the trailing line separator — the following blank separator is consumed \
                 by the payload's last line"
                    .to_string()
            } else {
                "drops the trailing line separator — the following line's text joins the \
                 payload's last line"
                    .to_string()
            }
        } else if !selected_terminated && payload_terminated {
            let delta =
                op.text.lines().count().cast_signed() - selected.lines().count().cast_signed();
            if delta == 0 {
                "adds a trailing line separator at the end of the document (no line-count change)"
                    .to_string()
            } else {
                format!("adds a trailing line separator; the document gains {delta} line(s)")
            }
        } else {
            format!(
                "the payload changes the following line count: {} selected line(s) become {}",
                selected.lines().count(),
                op.text.lines().count()
            )
        };
        // The line-number shift of the content after the range is the
        // NEWLINE-count delta: a payload without the range's terminator
        // borrows the following separator instead of adding a line.
        let shift = payload_newlines.cast_signed() - selected_newlines.cast_signed();
        let shift_note = if end >= text.len() {
            String::new()
        } else if shift == 0 {
            "; no following line-number shift".to_string()
        } else {
            format!("; later line numbers shift by {shift:+}")
        };
        warnings.push(format!(
            "op {index} (replace): {note}{shift_note}. Use kind=update to preserve the selected \
             range's line termination, or match the payload's trailing newline to the range."
        ));
    }
    warnings
}

/// The result of an element-batch edit: the standard [`UnifiedEditResult`]
/// plus the canonical target path (frontends render post-write lint
/// warnings against it, the MCP surface ignores it).
#[derive(Debug, Clone)]
pub struct ElementEditOutcome {
    /// The unified edit result (with `elements` reports attached).
    pub result: UnifiedEditResult,
    /// The doc's canonical path after any category move.
    pub path: std::path::PathBuf,
    /// The category move's verification report: the same account the
    /// rename arm produces (`rename_report`), assembled after every lock
    /// the move held is released. `None` for every other element batch —
    /// only a delegated move has inbound files to account for.
    pub verification: Option<crate::graph::RenameReport>,
}

/// Apply a batch of folded element operations ([`ElementOp`]) — the
/// frontmatter family, the link family, the block-elements family,
/// and the relationships family — related/
/// supersedes edges and comment adds over docs AND issues) to the
/// resolved target.
///
/// THE single seam both frontends route through: version preflight
/// (mandatory token, stale calls rejected with per-op
/// verdicts carrying expected/current tokens), one-site op validation
/// ([`ElementOp::prepare_text`]), and persistence through the canonical
/// checked write path. Nothing here duplicates the per-tool validation
/// logic the folded tools carry.
///
/// The element seam's artifact pass: the SAME produced-text gate
/// (source, fold integrity, conservation, markdown delta) and the
/// schema/conformance delta the splice path runs, under the vault's
/// write mode. Returns the payload's delta warnings; the strict mode
/// rejects a newly introduced finding whole-batch — output validation
/// is not attributable to one operation, the batch model's convention.
/// Both element pipelines (doc and issue) call this, so the element
/// seam and the splice seam run one rule.
fn element_artifact_warnings(
    vault: &crate::vault::Vault,
    target: &Target,
    before: &str,
    after: &str,
    rules: &crate::lint::MarkdownRules,
    addressing: &crate::edit_batch::ProducedTextAddressing<'_>,
) -> Result<Vec<crate::warning::Warning>, UnifiedEditError> {
    let mode = vault.conformance_writes_mode().map_err(|error| {
        UnifiedEditError::Batch(crate::edit_batch::EditBatchError::Persist(
            error.to_string(),
        ))
    })?;
    let display_path = crate::graph::vault_relative_path(vault, target.path());
    let new_lint = crate::edit_batch::validate_produced_text(
        target.protection_context(vault),
        target,
        before,
        after,
        rules,
        mode,
        addressing,
    )
    .map_err(|error| UnifiedEditError::Batch(EditBatchError::InvalidOutput(error.to_string())))?;
    let mut warnings: Vec<crate::warning::Warning> = new_lint
        .iter()
        .map(|finding| crate::warning::Warning::from_finding(finding, &display_path))
        .collect();
    warnings.extend(
        crate::edit_batch::effective_schema_warnings(vault, target, before, after, mode).map_err(
            |error| UnifiedEditError::Batch(EditBatchError::InvalidOutput(error.to_string())),
        )?,
    );
    Ok(warnings)
}

/// The structured warning a delegated element op emits on a dry run: the
/// operation is not simulated, so the result carries one `NOT-SIMULATED`
/// warning naming the op tag and why it stayed unvalidated.
fn delegated_dry_run_warning(
    vault: &crate::vault::Vault,
    target: &Target,
    tag: &str,
) -> crate::warning::Warning {
    let reason = match tag {
        "category_set" => "the category relocation is not validated or executed",
        "supersedes_add" | "supersedes_remove" | "deps_add" | "deps_remove" => {
            "the links seam writes both entities"
        }
        _ => "the line seam re-reads the target",
    };
    let display_path = crate::graph::vault_relative_path(vault, target.path());
    crate::warning::Warning::new(
        "NOT-SIMULATED",
        crate::warning::WarningSeverity::Warning,
        display_path,
        0,
        0,
        format!("dry run: {tag} not simulated — {reason}"),
    )
}

/// The byte spans an element batch explicitly addresses for replacement:
/// each `comment_update` op addresses its comment's own body span in the
/// pre-edit text. The conservation guard exempts headings whose start
/// lies inside one of these spans.
fn element_addressed_spans(before: &str, ops: &[ElementOp]) -> Vec<std::ops::Range<usize>> {
    ops.iter()
        .filter_map(|op| match op {
            ElementOp::CommentUpdate(inner) => {
                crate::comment::comment_body_span(before, &inner.comment_id)
            }
            _ => None,
        })
        .collect()
}

/// The section titles an element batch explicitly addresses for removal
/// (`section_delete` and every heading nested under it) — the
/// conservation guard's title attribution.
fn element_addressed_titles(before: &str, ops: &[ElementOp]) -> Vec<String> {
    fn push_subtree(heading: &crate::parse::Heading, out: &mut Vec<String>) {
        out.push(heading.title.clone());
        for child in &heading.children {
            push_subtree(child, out);
        }
    }
    fn match_path(
        headings: &[crate::parse::Heading],
        path: &[String],
        out: &mut Vec<String>,
    ) -> bool {
        for heading in headings {
            if path.first().is_some_and(|title| *title == heading.title) {
                if path.len() == 1 {
                    push_subtree(heading, out);
                    return true;
                }
                if match_path(&heading.children, &path[1..], out) {
                    return true;
                }
            }
        }
        false
    }
    let mut titles = Vec::new();
    for op in ops {
        if let ElementOp::SectionDelete(inner) = op
            && !inner.path.is_empty()
        {
            match_path(
                &crate::parse::flat_headings(before),
                &inner.path,
                &mut titles,
            );
        }
    }
    titles
}

/// Semantics established across the slices:
///
/// - the entity comes from the resolved TARGET (the unified-IR
///   convention): docs run the doc text pipeline, issues run the issue
///   pipeline; every op declares entity support
///   ([`ElementOp::supports`]) and an unsupported combination rejects
///   per operation;
/// - delegated ops — `category_set` (file move), the supersedes and
///   deps pairs (two-entity writes through the links seam), and the line
///   trio (unified line seam) — run ALONE in
///   their batch and execute through their own seams;
/// - the vault-wide link-target context is resolved ONCE per batch
///   — only when some op consumes it — never per op;
/// - `dry_run` honors text mutations without writing; a text candidate
///   returned is the canonical prepared result. Delegated ops are not
///   simulated: each emits one structured `NOT-SIMULATED` warning, its
///   `elements` report keeps `op` and `changed: false` with no details
///   note, and no `ops` verdict is synthesised.
///
/// # Errors
///
/// [`UnifiedEditError::Rejected`] when any op fails its constructor or
/// the version gate (one structured verdict per input op in input order,
/// nothing written); [`UnifiedEditError::Docs`] / [`UnifiedEditError::Issues`]
/// / [`UnifiedEditError::Links`] for entity resolution and persistence
/// failures; [`UnifiedEditError::Batch`] carries the stale-version
/// tokens when a write loses a pre-write race.
pub fn edit_elements(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    ops: &[ElementOp],
    dry_run: bool,
    include_text: bool,
) -> Result<ElementEditOutcome, UnifiedEditError> {
    // One bounded local telemetry event per element
    // call — the element seam is the primary mutation path for agents
    // (MCP `edit` element ops + the CLI porcelain families), so the
    // typed class must reach the telemetry counters here. The doc_type is
    // resolved best-effort (an unresolvable target reports `unknown`).
    let doc_type = crate::target::resolve(vault, reference).map_or_else(
        |_| "unknown".to_string(),
        |target| target.kind().wire_name().to_string(),
    );
    let outcome = edit_elements_pipeline(
        vault,
        reference,
        version,
        ops,
        dry_run,
        include_text,
        &|_, _| {},
    );
    let _ = crate::telemetry::edit_outcome_classified(
        "edit",
        &doc_type,
        outcome.as_ref().map(|outcome| &outcome.result),
    );
    outcome
}

/// Test-only seam exposing the element pipeline with a hook run after a
/// category move lands and before the final write — the window a
/// post-commit failure opens.
#[doc(hidden)]
pub fn edit_elements_with_move_hook_for_test(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    ops: &[ElementOp],
    after_move: &dyn Fn(crate::doc::MovePhase, &std::path::Path),
) -> Result<ElementEditOutcome, UnifiedEditError> {
    edit_elements_pipeline(vault, reference, version, ops, false, false, after_move)
}

/// The pipeline body of [`edit_elements`] (split so the public seam can
/// emit its one bounded telemetry event around the whole call).
#[expect(
    clippy::too_many_lines,
    reason = "one readable pipeline: gate -> validate chain -> move/persist -> assemble"
)]
fn edit_elements_pipeline(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    ops: &[ElementOp],
    dry_run: bool,
    include_text: bool,
    after_move: &dyn Fn(crate::doc::MovePhase, &std::path::Path),
) -> Result<ElementEditOutcome, UnifiedEditError> {
    use crate::element_ops::PrepareCtx;
    use crate::element_ops::{ElementOpReport, category_details};

    let target = crate::target::resolve(vault, reference)?;
    // A register entry was authored by the repository, so the operations
    // that would write nask metadata into it — the frontmatter family and
    // the comment-write pair — are refused by name before the kind is
    // consulted. Protection follows authorship: the reason is the register
    // membership, whatever kind the resolver reports for the path.
    if target.protection_context(vault).is_registered()
        && let Some(verdicts) = register_refusal(reference, ops)
    {
        return Err(UnifiedEditError::Rejected(verdicts.into()));
    }
    match target.kind() {
        crate::target::TargetKind::ImportedDoc => {}
        crate::target::TargetKind::LiveIssue | crate::target::TargetKind::ArchivedIssue => {
            return edit_elements_issue(vault, &target, version, ops, dry_run, include_text);
        }
        crate::target::TargetKind::PlainMarkdown => {
            let reason =
                "element edits apply to nask docs and issues; this target is plain Markdown"
                    .to_string();
            let suggestion =
                format!("pass a doc id/path under docs/ or an issue id instead of {reference:?}");
            let verdicts: Vec<OpVerdict> = (0..ops.len())
                .map(|index| {
                    OpVerdict::fail(index, EditKind::Update, reason.clone(), suggestion.clone())
                })
                .collect();
            return Err(UnifiedEditError::Rejected(verdicts.into()));
        }
    }
    let doc = crate::doc::read_doc(vault, reference)?;
    let path = doc.path.clone();
    let current_version = doc.version();
    let snapshot_text = doc.doc.to_markdown();
    // The edited doc's vault-relative path and canonical id — the
    // self-link rejection references for the link/related ops.
    let self_target = doc
        .path
        .strip_prefix(&vault.root)
        .unwrap_or(&doc.path)
        .display()
        .to_string();
    let self_id = doc.field_str("id");

    // Version gate first (mirrors line_edit), CLASS-AWARE (the ONE
    // policy seam): a supplied token is always compared and
    // enforced (optional-and-honoured); absence rejects per operation
    // ONLY on the mandatory classes — relaxed append/insert ops proceed
    // through the internal in-call CAS read-modify-write below. The
    // rejection is the typed `precondition_required` class, never a
    // transport error.
    let unsupplied = crate::mutation::sent_token_of(version).is_none();
    let precondition = crate::mutation::check(&current_version, Some(version), reference);
    let relaxed = unsupplied && ops.iter().all(|op| op.guard_class().is_relaxed());
    if let Err(error) = &precondition
        && !ops.is_empty()
        && !relaxed
    {
        return Err(stale_rejection(ops.len(), error).with_rejection_version(&current_version));
    }

    // Entity support on the doc side: the dependency pair is
    // issue-to-issue (the only doc-unsupported family) and rejects per
    // operation.
    let unsupported: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| !op.supports(crate::target::TargetKind::ImportedDoc))
        .map(|(index, _)| index)
        .collect();
    if !unsupported.is_empty() {
        let verdicts: Vec<OpVerdict> = ops
            .iter()
            .enumerate()
            .map(|(index, op)| {
                if unsupported.contains(&index) {
                    OpVerdict::fail(
                        index,
                        op.edit_kind(),
                        format!(
                            "{} does not apply to doc targets: dependency edges \
                             (blocked_by/blocks) are issue-to-issue",
                            op.tag()
                        ),
                        "run the op against an issue id; doc-side edges use related \
                         or supersedes"
                            .to_string(),
                    )
                } else {
                    OpVerdict::pass(index, op.edit_kind())
                }
            })
            .collect();
        return Err(
            UnifiedEditError::Rejected(verdicts.into()).with_rejection_version(&current_version)
        );
    }

    // Delegated ops (file moves, two-entity supersedes/deps writes, line
    // edits) compose with nothing: each re-reads its entity from disk,
    // so other uncommitted text would be dropped silently.
    let delegating = ops.iter().filter(|op| op.delegated()).count();
    if delegating > 0 && ops.len() > 1 {
        let reason = "category_set, the two-entity pairs (supersedes, deps), and line edits \
             run alone: each re-reads its entity from disk and composes with nothing"
            .to_string();
        let suggestion =
            "send the delegated op as the sole op of this call; run the remaining ops afterward"
                .to_string();
        let verdicts: Vec<OpVerdict> = (0..ops.len())
            .map(|index| {
                OpVerdict::fail(index, EditKind::Update, reason.clone(), suggestion.clone())
            })
            .collect();
        return Err(
            UnifiedEditError::Rejected(verdicts.into()).with_rejection_version(&current_version)
        );
    }

    // The vault-wide link-target context is resolved ONCE per batch
    // (and only when some op consumes it) — never per op.
    let needs_targets = ops.iter().any(ElementOp::needs_targets);
    let targets = if needs_targets {
        Some(crate::element_ops::link_targets(vault).map_err(
            |error: crate::element_ops::ElementOpError| {
                UnifiedEditError::Links(crate::links::LinksError::Edit(
                    crate::parse::ParseError::EditFailed {
                        op: "link_targets",
                        message: error.reason().to_string(),
                    },
                ))
            },
        )?)
    } else {
        None
    };
    let ctx = PrepareCtx {
        vault,
        self_target: &self_target,
        self_id: self_id.as_deref(),
        entity: crate::target::TargetKind::ImportedDoc,
        span: crate::edit_ops::SpanOwnership::for_context(target.protection_context(vault)),
        targets: targets.as_ref(),
    };

    // Retained so late arms can move `snapshot_text`; compared exactly
    // once when assembling `changed`.
    let baseline_for_compare = snapshot_text.clone();
    let mut slots: Vec<Option<ElementOpReport>> = vec![None; ops.len()];
    let mut verdicts: Vec<OpVerdict> = Vec::with_capacity(ops.len());
    let mut text = snapshot_text.clone();
    let mut chain_failed = false;
    for (index, op) in ops.iter().enumerate() {
        // Delegated ops do not participate in the text pipeline; they
        // validate and execute after the text chain below.
        if op.delegated() {
            continue;
        }
        match op.prepare_text(&text, &ctx) {
            Ok(prepared) => {
                let report = ElementOpReport::text(op.tag(), &prepared);
                text = prepared.text;
                verdicts.push(OpVerdict::pass(index, op.edit_kind()));
                slots[index] = Some(report);
            }
            Err(error) => {
                chain_failed = true;
                verdicts.push(OpVerdict::fail(
                    index,
                    op.edit_kind(),
                    error.to_string(),
                    error.suggestion().to_string(),
                ));
            }
        }
    }

    if chain_failed {
        // Classify nothing further; nothing was written. Surviving pass
        // verdicts ride along so exactly which ops were usable is known.
        return Err(
            UnifiedEditError::Rejected(verdicts.into()).with_rejection_version(&current_version)
        );
    }

    let changed_reports = slots.iter().flatten().any(|report| report.changed);

    // The element half of the artifact gate: validate the canonical candidate the write
    // seam will persist — the same post-`prepare_doc_text` boundary the
    // splice path gates. Typed transforms may produce a temporary managed-
    // tail intermediate: replacing the inner `## Comments` section leaves
    // the old enclosing `</details>` outside that section range until doc
    // preparation unfolds/refolds the complete tail. Reject NEW findings
    // in the canonical candidate, never that transient wrapper. Output
    // validation failures cannot be attributed to one operation, so the
    // failure is whole-batch — the batch model's convention.
    //
    // The schema/conformance DELTA gate runs on the same
    // simulated text (dry runs included) — a NEW schema or conformance
    // Error rejects whole-batch with zero bytes written, and tolerated
    // pre-existing findings ride the success payload's `warnings`. The
    // element seam and the splice seam now share one rule.
    // Both seams share one rule: the produced-text gate (source, fold
    // integrity, conservation, markdown delta) and the schema/conformance
    // delta run on the canonical candidate (dry runs included) under the
    // vault's write mode. The default mode demotes newly introduced
    // findings to the payload's `warnings`; the strict mode rejects
    // whole-batch with zero bytes written.
    let mut warnings: Vec<crate::warning::Warning> = Vec::new();
    let mut canonical_candidate: Option<String> = None;
    if text != snapshot_text {
        let rules = crate::lint::vault_markdown_rules(vault);
        let candidate = crate::doc::canonicalize_doc_text(vault, &path, &snapshot_text, &text)?;
        let addressed_spans = element_addressed_spans(&snapshot_text, ops);
        let addressed_titles = element_addressed_titles(&snapshot_text, ops);
        let addressing = crate::edit_batch::ProducedTextAddressing {
            spans: &addressed_spans,
            titles: &addressed_titles,
        };
        warnings = element_artifact_warnings(
            vault,
            &target,
            &snapshot_text,
            &candidate,
            &rules,
            &addressing,
        )?;
        canonical_candidate = Some(candidate);
    }
    if dry_run {
        for op in ops.iter().filter(|op| op.delegated()) {
            warnings.push(delegated_dry_run_warning(vault, &target, op.tag()));
        }
    }

    // Delegated execution: the category move goes through its own checked
    // seam; the supersedes pair goes through the links seam (the
    // two-entity checked writer); a line op goes through the unified
    // line seam. Everything else persists through the checked write path.
    let category_op = ops.iter().enumerate().find_map(|(index, op)| match op {
        ElementOp::CategorySet(inner) => Some((index, inner)),
        _ => None,
    });
    let supersedes_op = ops.iter().enumerate().find_map(|(index, op)| match op {
        ElementOp::SupersedesAdd(inner) => Some((index, true, &inner.target)),
        ElementOp::SupersedesRemove(inner) => Some((index, false, &inner.target)),
        _ => None,
    });
    let line_op = ops
        .iter()
        .enumerate()
        .find_map(|(index, op)| op.line_edit_op().map(|edit| (index, op.tag(), edit)));
    // Delegated execution — ONE of the three seams runs (the delegation
    // gate guarantees a single delegated op per batch): the category
    // move re-reads and skips the text write entirely; the supersedes
    // pair writes both entities through the links seam; a line edit
    // resolves against a fresh snapshot and persists through the
    // unified line seam. Everything else persists
    // through the checked text write.
    let mut verification: Option<crate::graph::RenameReport> = None;
    let (final_text, final_version, post_move_path) = match (category_op, supersedes_op, line_op) {
        (Some((index, _cat)), _, _) if dry_run => {
            slots[index] = Some(ElementOpReport {
                op: "category_set".to_string(),
                changed: false,
                details: Vec::new(),
                keys: Vec::new(),
                from: None,
                to: None,
            });
            (text, current_version, None)
        }
        (Some((index, cat)), _, _) => {
            let change = crate::doc::set_doc_category_checked_with_move_hook(
                vault,
                reference,
                version,
                &cat.category,
                after_move,
            )?;
            // The account is the transaction's own coverage, assembled by
            // the ONE report builder the rename arm uses. The move's
            // locks are released by the time it returns, so no account
            // work runs under the directory key.
            verification = Some(crate::graph::rename_report(
                vault,
                &change.from,
                &change.to,
                crate::graph::RenameCoverage {
                    rewritten: &change.rewritten,
                    skipped: &change.skipped,
                    managed_write: change.managed_write,
                    register: Some(&change.register),
                    stale_forward_targets: &change.stale_forward_targets,
                },
                &text,
            ));
            let (_, phrase) = category_details(&change.from, &change.to);
            slots[index] = Some(ElementOpReport {
                op: "category_set".to_string(),
                changed: change.from != change.to,
                details: vec![phrase],
                keys: Vec::new(),
                from: Some(change.from.display().to_string()),
                to: Some(change.to.display().to_string()),
            });
            // The move carries its own landed text and token: a read after
            // the commit would turn a landed, unreadable destination into
            // a failure for a move that already finished.
            (change.text, change.version, Some(change.to))
        }
        (None, Some((index, is_add, _edge_target)), _) if dry_run => {
            slots[index] = Some(ElementOpReport {
                op: if is_add {
                    "supersedes_add"
                } else {
                    "supersedes_remove"
                }
                .to_string(),
                changed: false,
                details: Vec::new(),
                keys: Vec::new(),
                from: None,
                to: None,
            });
            (text, current_version, None)
        }
        (None, Some((index, is_add, edge_target)), _) => {
            let doc_id = doc.field_str("id").unwrap_or_else(|| reference.to_string());
            let out = if is_add {
                crate::links::doc_supersedes_add(vault, &doc_id, edge_target, version)?
            } else {
                crate::links::doc_supersedes_remove(vault, &doc_id, edge_target, version)?
            };
            let verb = match (is_add, out.changed) {
                (true, true) => "added",
                (true, false) => "already present",
                (false, true) => "removed",
                (false, false) => "no-op",
            };
            slots[index] = Some(ElementOpReport {
                op: if is_add {
                    "supersedes_add"
                } else {
                    "supersedes_remove"
                }
                .to_string(),
                changed: out.changed,
                details: vec![
                    format!("{verb} supersedes edge {} -> {edge_target}", out.id),
                    format!("supersedes: [{}]", out.supersedes.join(", ")),
                    format!("superseded_by: [{}]", out.superseded_by.join(", ")),
                ],
                keys: Vec::new(),
                from: None,
                to: None,
            });
            // The links seam wrote both entities; the post-state is
            // authoritative from disk (read-back contract).
            let after = crate::doc::read_doc(vault, &doc_id)?;
            (after.doc.to_markdown(), after.version(), None)
        }
        (None, None, Some((index, tag, _edit))) if dry_run => {
            slots[index] = Some(ElementOpReport {
                op: tag.to_string(),
                changed: false,
                details: Vec::new(),
                keys: Vec::new(),
                from: None,
                to: None,
            });
            (text, current_version, None)
        }
        (None, None, Some((index, tag, edit))) => {
            // The report resolves against the PRE-edit text, so it is
            // built before the seam consumes the op.
            let details = line_report_details(&edit, report_line_target(vault, &target, &edit));
            // An ANCHORED, tokenless line insert is the
            // relaxed class — the delegated seam runs its in-call
            // CAS-RMW by binding the write to the token of the bytes it
            // re-reads (the snapshot token); a supplied token passes
            // through unchanged. A line-number-only insert stays
            // mandatory: its empty token reaches the line seam's gate
            // and rejects typed.
            let line_token = if version.is_empty() && edit.insert_anchored() {
                current_version.as_str()
            } else {
                version
            };
            let line_result = line_edit_seam(
                vault,
                reference,
                line_token,
                std::slice::from_ref(&edit),
                include_text,
            )?;
            slots[index] = Some(ElementOpReport {
                op: tag.to_string(),
                changed: line_result.changed,
                details,
                keys: Vec::new(),
                from: None,
                to: None,
            });
            return Ok(ElementEditOutcome {
                result: UnifiedEditResult {
                    elements: slots.into_iter().flatten().collect(),
                    ..line_result
                },
                path,
                verification: None,
            });
        }
        (None, None, None) if dry_run => {
            (canonical_candidate.unwrap_or(text), current_version, None)
        }
        (None, None, None) if text != snapshot_text => {
            // The relaxed-tokenless call's internal in-call
            // CAS-RMW binds the write to the snapshot's token — the
            // checked writer re-reads under the target lock and CASes
            // against THOSE bytes, so a concurrent writer that lands in
            // the window is a loud typed stale rejection, never a
            // silent lost update.
            let cas_token = if version.is_empty() {
                &current_version
            } else {
                version
            };
            let written = crate::doc::write_doc_text_checked(vault, reference, cas_token, &text)
                .map_err(stale_write_error)?;
            (
                written.doc.to_markdown(),
                written.version(),
                Some(written.path),
            )
        }
        (None, None, None) => (snapshot_text, current_version, None),
    };

    let final_path = post_move_path.unwrap_or(path);
    let overall_changed = changed_reports || final_text != baseline_for_compare;
    let bounded = crate::warning::BoundedWarnings::new(warnings);
    Ok(ElementEditOutcome {
        result: UnifiedEditResult {
            target: TargetKind::ImportedDoc,
            text: Some(final_text),
            text_omitted: false,
            version: final_version,
            changed: overall_changed,
            operation_count: ops.len(),
            kinds: ops
                .iter()
                .map(|op| UnifiedEditKind::from(op.edit_kind()))
                .collect(),
            ops: verdicts,
            history_entry: None,
            dry_run,
            match_kind: crate::line_edit::MatchKind::Exact,
            similarity: None,
            verify_hint: None,
            did_heal: false,
            verify: Vec::new(),
            elements: slots.into_iter().flatten().collect(),
            reparse_ok: true,
            new_lint_findings: 0,
            links_resolved: 0,
            links_broken: 0,
            links_verified: false,
            warnings: bounded.warnings,
            warnings_count: bounded.count,
            warnings_truncated: bounded.truncated,
            advisories: Vec::new(),
            target_display_path: Some(crate::graph::vault_relative_path(vault, &final_path)),
        }
        .with_edit_verification(
            vault,
            &crate::graph::vault_relative_path(vault, &final_path),
            &baseline_for_compare,
            crate::edit_ops::SpanOwnership::for_context(target.protection_context(vault)),
        )
        .apply_text_policy(include_text),
        path: final_path,
        verification,
    })
}

/// The register refusal of one element batch: a registered file carries
/// no frontmatter and no managed comment thread, so the operations that
/// would write either are refused by name. Every input op gets one verdict
/// in input order — the refused ops carry the register clause, the rest
/// pass, because the batch is rejected as a whole and nothing is written.
///
/// `None` when no op in the batch touches a refused surface, so a body op
/// keeps its own path (it is bounded by the produced-text frontmatter
/// invariant, not by its name).
fn register_refusal(reference: &str, ops: &[ElementOp]) -> Option<Vec<OpVerdict>> {
    if !ops.iter().any(ElementOp::refused_on_registered) {
        return None;
    }
    let verdicts = ops
        .iter()
        .enumerate()
        .map(|(index, op)| {
            let kind = op.edit_kind();
            if !op.refused_on_registered() {
                return OpVerdict::pass(index, kind);
            }
            let reason = if matches!(op, ElementOp::CommentAdd(_) | ElementOp::CommentUpdate(_)) {
                format!(
                    "comment writes do not apply to a registered file: {reference} is declared \
                     in managed_paths in nask.yaml, and a registered file carries no managed \
                     comment thread"
                )
            } else {
                format!(
                    "frontmatter edits do not apply to a registered file: {reference} is \
                     declared in managed_paths in nask.yaml, and a registered file carries no \
                     frontmatter"
                )
            };
            OpVerdict::fail(
                index,
                kind,
                reason,
                "edit the file's body as ordinary content instead; its register entry owns the \
                 file's identity",
            )
        })
        .collect();
    Some(verdicts)
}

/// The issue pipeline of the element-op seam: the relationships family
/// (related add/remove, supersedes add/remove, comment add) applied to a
/// resolved issue target — live or archived — plus the body-content
/// family (sections, tables, items, callouts, code blocks, details) and
/// the line ops on live issues.
///
/// Mirrors the doc pipeline's gates (version preflight with per-op
/// verdicts, delegated-ops-run-alone, batch-level link targets) and
/// the retired issue tools' semantics:
///
/// - body ops (related add/remove, the content family) chain on the
///   issue body through the same single-site constructor; each applied
///   op's `history_action` records the issue history entry the retired
///   tools appended, and a changed batch whose ops carry no such entry
///   records one `body: updated` (the whole-body write's fact);
/// - comment ops apply through `Issue::add_comment` (struct-threaded —
///   the issue body carries no `## Comments` section; the canonical
///   render owns it) and record `comment added: <id>` themselves;
/// - supersedes ops delegate to the links seam and run alone;
/// - live issues persist through `write_issue_checked`; archived
///   issues append the corrected record via `archive::write_archived`
///   (no markdown round-trip — the retired comment seam's mechanics).
#[expect(
    clippy::too_many_lines,
    reason = "one readable pipeline: gates -> body/comment chain -> delegated supersedes -> persist"
)]
fn edit_elements_issue(
    vault: &crate::vault::Vault,
    target: &Target,
    version: &str,
    ops: &[ElementOp],
    dry_run: bool,
    include_text: bool,
) -> Result<ElementEditOutcome, UnifiedEditError> {
    use crate::element_ops::{ElementOpReport, PrepareCtx};

    let issue_id = target
        .identifier()
        .ok_or_else(|| {
            UnifiedEditError::Issues(crate::issue::IssueError::NotFound(format!(
                "issue target {target:?} carries no id"
            )))
        })?
        .to_string();
    let archived = target.kind() == crate::target::TargetKind::ArchivedIssue;
    // An archived element-op RMW is ONE per-archive-path critical
    // section (resolve → flock → read → validate → append), the
    // same span discipline as the archive.rs direct-JSON trio (:674/:709/
    // :769). The effective record and the version token are read UNDER the
    // flock, so a concurrent process can never derive a corrected record
    // from a stale snapshot; a losing racer is a loud stale-version
    // rejection, never a silent lost update.
    //
    // The guard is owned by the STRUCT path ONLY. Delegated ops
    // (the supersedes pair, line edits) are self-locking complete RMWs —
    // they run alone and re-read their entity — so holding the archive
    // flock across their execution would re-enter the same digest lock and
    // nested-ex self-deadlock. The batch gate rejects any mix of delegated
    // and non-delegated ops, so: non-delegated archived batch → guard (the
    // non-delegated archived span); delegated archived batch → no guard,
    // the seam locks itself (release-before-delegation).
    let needs_archive_guard = archived && ops.iter().any(|op| !op.delegated());
    let archive_lock: Option<crate::archive::ArchivedLockedRead> = if needs_archive_guard {
        Some(crate::archive::read_archived_for(vault, &issue_id)?)
    } else {
        None
    };
    let mut issue = match &archive_lock {
        Some(locked) => locked.record.clone().ok_or_else(|| {
            UnifiedEditError::Issues(crate::issue::IssueError::NotFound(format!(
                "archived issue {issue_id} has no effective record"
            )))
        })?,
        None => crate::issue::read_issue(vault, &issue_id)?,
    };
    let before_text = crate::issue::render_issue(&issue);
    let current_version = issue.version();
    // The CAS token: a tokenless relaxed call binds its
    // write to the token of the bytes it read (the dual-token snapshot),
    // so the checked writer's lock-held re-check is a true CAS against
    // those bytes — a concurrent writer in the window rejects loudly.
    let cas_token = if version.is_empty() {
        current_version.clone()
    } else {
        version.to_string()
    };

    // The version gate runs through the ONE policy seam over the
    // dual-token contract, CLASS-AWARE: a
    // supplied token is always compared and enforced; absence rejects
    // ONLY on the mandatory classes — the relaxed append ops
    // (comment_add, related_add) proceed through the internal in-call
    // CAS read-modify-write below. The rejection is the typed
    // `precondition_required` class, never a transport error.
    let unsupplied = crate::mutation::sent_token_of(version).is_none();
    let precondition = crate::issue::check_issue_version_on_disk(vault, &issue, version);
    let relaxed = unsupplied && ops.iter().all(|op| op.guard_class().is_relaxed());
    if let Err(error) = &precondition
        && !ops.is_empty()
        && !relaxed
    {
        return Err(stale_rejection(ops.len(), error).with_rejection_version(&current_version));
    }

    // Entity support: doc-only ops on an issue reject per operation
    // (the relationships family is the only entity expansion).
    // The delegation exemption is the TWO-ENTITY PAIRS: the issue
    // pipeline executes just the supersedes and deps pairs through the
    // links seam, so category_set must not ride the exemption — it
    // rejects loudly (without this it falls through every net and
    // silently no-ops).
    let unsupported: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| {
            let delegated_executed = matches!(
                op,
                ElementOp::SupersedesAdd(_)
                    | ElementOp::SupersedesRemove(_)
                    | ElementOp::DepsAdd(_)
                    | ElementOp::DepsRemove(_)
            );
            !op.supports(target.kind()) && !delegated_executed
        })
        .map(|(index, _)| index)
        .collect();
    // The span door is kind-uniform: a body-content op whose section path
    // names or resolves into the managed `## Comments` span takes the same
    // refusal as the doc seam. The issue-side body family addresses the
    // description region, where the span never appears, so the door is
    // computed against the full render — the text the span lives in.
    let span_failures: Vec<(usize, String)> = ops
        .iter()
        .enumerate()
        .filter(|(index, _)| !unsupported.contains(index))
        .filter_map(|(index, op)| {
            op.section_paths()
                .into_iter()
                .find_map(|path| {
                    let refs: Vec<&str> = path.iter().map(String::as_str).collect();
                    crate::edit_ops::span_write_refusal(
                        &before_text,
                        &refs,
                        crate::edit_ops::SpanOwnership::for_context(
                            target.protection_context(vault),
                        ),
                    )
                })
                .map(|message| (index, message))
        })
        .collect();
    let delegating = ops.iter().filter(|op| op.delegated()).count();
    if !unsupported.is_empty() || !span_failures.is_empty() || (delegating > 0 && ops.len() > 1) {
        let verdicts: Vec<OpVerdict> = ops
            .iter()
            .enumerate()
            .map(|(index, op)| {
                if unsupported.contains(&index) {
                    // The rejection enumerates the issue side's supported
                    // families and the remaining doc-only exclusions, so
                    // the recovery never has to guess.
                    let (reason, suggestion) = if archived {
                        (
                            format!(
                                "{} does not apply to archived issue records: the \
                                 body-content and link families edit live issues only, \
                                 and frontmatter and category are doc-only",
                                op.tag()
                            ),
                            "edit the live issue instead; archived records keep the \
                             relationships and line ops"
                                .to_string(),
                        )
                    } else {
                        (
                            format!(
                                "{} does not apply to issue targets: issue-side edits \
                                 cover links, wikilinks, body content (sections, tables, \
                                 items, callouts, code blocks, details), lines, related, \
                                 supersedes, and deps; comment writes stay with the \
                                 comments tool; frontmatter and category stay doc-only",
                                op.tag()
                            ),
                            "edit a doc target with this op, or use issue_update for \
                             issue fields (its subtask op toggles the ## Subtasks \
                             checklist)"
                                .to_string(),
                        )
                    };
                    OpVerdict::fail(index, op.edit_kind(), reason, suggestion)
                } else if let Some((_, message)) =
                    span_failures.iter().find(|(peer, _)| *peer == index)
                {
                    OpVerdict::fail(
                        index,
                        op.edit_kind(),
                        message.clone(),
                        crate::element_ops::BLOCK_FALLBACK.to_string(),
                    )
                } else if op.delegated() && ops.len() > 1 {
                    OpVerdict::fail(
                        index,
                        op.edit_kind(),
                        "delegated ops (the two-entity pairs and line edits) run alone: \
                         each re-reads its entity from disk and composes with nothing"
                            .to_string(),
                        "send the delegated op as the sole op of this call; run the \
                         remaining ops afterward"
                            .to_string(),
                    )
                } else {
                    OpVerdict::pass(index, op.edit_kind())
                }
            })
            .collect();
        let rejected = verdicts.iter().any(|verdict| !verdict.ok);
        if rejected {
            return Err(UnifiedEditError::Rejected(verdicts.into())
                .with_rejection_version(&current_version));
        }
    }

    // One vault-wide link-target scan per batch (related adds
    // validate targets against it).
    let needs_targets = ops.iter().any(ElementOp::needs_targets);
    let targets = needs_targets
        .then(|| {
            crate::element_ops::link_targets(vault).map_err(|error| {
                UnifiedEditError::Rejected(UnifiedEditRejection::from(
                    (0..ops.len())
                        .map(|index| {
                            OpVerdict::fail(
                                index,
                                EditKind::Update,
                                error.to_string(),
                                "retry the batch; the vault-wide link-target scan failed"
                                    .to_string(),
                            )
                        })
                        .collect::<Vec<_>>(),
                ))
                .with_rejection_version(&current_version)
            })
        })
        .transpose()?;
    // The issue's own configured path: derived through the
    // canonical path builder, so custom `paths.issues` layouts and
    // project layouts match the real file the link targets carry.
    let self_target = crate::graph::vault_relative_path(
        vault,
        &crate::issue::issue_path_for(
            vault,
            issue.project.as_deref(),
            issue.status,
            &issue.id,
            &issue.slug,
        ),
    );
    let issue_id_for_ctx = issue.id.clone();
    let ctx = PrepareCtx {
        vault,
        self_target: &self_target,
        self_id: Some(&issue_id_for_ctx),
        entity: target.kind(),
        span: crate::edit_ops::SpanOwnership::for_context(target.protection_context(vault)),
        targets: targets.as_ref(),
    };

    // One identity read + one timestamp per batch (the retired seams
    // resolved both once per call).
    let needs_author = ops.iter().any(|op| matches!(op, ElementOp::CommentAdd(_)));
    let author = needs_author
        .then(|| crate::author::resolve(vault).map_err(UnifiedEditError::from))
        .transpose()?;
    let at = crate::issue::now_rfc3339();

    let mut body = issue.body.clone();
    let mut slots: Vec<Option<ElementOpReport>> = vec![None; ops.len()];
    let mut verdicts: Vec<OpVerdict> = Vec::with_capacity(ops.len());
    let mut chain_failed = false;
    // Archive emitters: the applied deltas (struct-threaded ops only)
    // and whether any op edited the BODY (body edits re-snapshot).
    let mut applied_deltas: Vec<crate::archive::DeltaAction> = Vec::new();
    let mut body_changed = false;
    let mut body_entry_needed = false;
    for (index, op) in ops.iter().enumerate() {
        if op.delegated() {
            // Validated by the gate above; executed after the chain.
            continue;
        }
        match op {
            ElementOp::CommentAdd(inner) => {
                // Struct-threaded: the id assignment, nesting rules, and
                // malformed-section handling stay in
                // `comment::comment_add` (via `Issue::add_comment`).
                let Some(author) = author.as_deref() else {
                    chain_failed = true;
                    verdicts.push(OpVerdict::fail(
                        index,
                        op.edit_kind(),
                        "internal: comment author not resolved for this batch".to_string(),
                        "retry the batch".to_string(),
                    ));
                    continue;
                };
                match issue.add_comment(&inner.body, author, &at, inner.reply_to.as_deref()) {
                    Ok(comment) => {
                        let reply = inner
                            .reply_to
                            .as_deref()
                            .map_or_else(String::new, |parent| format!(" (reply to {parent})"));
                        slots[index] = Some(ElementOpReport {
                            op: op.tag().to_string(),
                            changed: true,
                            details: vec![format!(
                                "{} comment {}{reply} added by {author}",
                                issue.id, comment.id
                            )],
                            keys: Vec::new(),
                            from: None,
                            to: None,
                        });
                        verdicts.push(OpVerdict::pass(index, op.edit_kind()));
                        if archived {
                            applied_deltas.push(crate::archive::DeltaAction::CommentAdd {
                                body: inner.body.clone(),
                                author: author.to_string(),
                                reply_to: inner.reply_to.clone(),
                            });
                        }
                    }
                    Err(error) => {
                        chain_failed = true;
                        verdicts.push(OpVerdict::fail(
                            index,
                            op.edit_kind(),
                            error.to_string(),
                            crate::element_ops::comment_suggestion(&error),
                        ));
                    }
                }
            }
            ElementOp::CommentUpdate(inner) => {
                // Struct-threaded like the add: the id lookup and the
                // body replacement stay in `comment::comment_update`
                // (via `Issue::update_comment`), so validation matches
                // the doc side exactly.
                match issue.update_comment(&inner.comment_id, &inner.body, &at) {
                    Ok(comment) => {
                        slots[index] = Some(ElementOpReport {
                            op: op.tag().to_string(),
                            changed: true,
                            details: vec![format!("{} comment {} updated", issue.id, comment.id)],
                            keys: Vec::new(),
                            from: None,
                            to: None,
                        });
                        verdicts.push(OpVerdict::pass(index, op.edit_kind()));
                        if archived {
                            applied_deltas.push(crate::archive::DeltaAction::CommentUpdate {
                                comment_id: inner.comment_id.clone(),
                                body: inner.body.clone(),
                            });
                        }
                    }
                    Err(error) => {
                        chain_failed = true;
                        verdicts.push(OpVerdict::fail(
                            index,
                            op.edit_kind(),
                            error.to_string(),
                            crate::element_ops::comment_suggestion(&error),
                        ));
                    }
                }
            }
            other => {
                body_changed = true;
                match other.prepare_text(&body, &ctx) {
                    Ok(prepared) => {
                        let report = ElementOpReport::text(op.tag(), &prepared);
                        // A changed op with no semantic entry of its own
                        // arms the batch-level `body: updated` fact
                        // (recorded once below); the relationships ops
                        // record their own entries and do not double-log.
                        body_entry_needed |= prepared.changed && prepared.history_action.is_none();
                        body = prepared.text;
                        if let Some(action) = &prepared.history_action {
                            issue.record_change(&at, action);
                        }
                        verdicts.push(OpVerdict::pass(index, op.edit_kind()));
                        slots[index] = Some(report);
                    }
                    Err(error) => {
                        chain_failed = true;
                        verdicts.push(OpVerdict::fail(
                            index,
                            op.edit_kind(),
                            error.to_string(),
                            error.suggestion().to_string(),
                        ));
                    }
                }
            }
        }
    }

    if chain_failed {
        return Err(
            UnifiedEditError::Rejected(verdicts.into()).with_rejection_version(&current_version)
        );
    }
    // The semantic log records the fact, never the content: one
    // `body: updated` entry per changed batch whose ops carry no semantic
    // entry of their own — the same fact the whole-body write records,
    // written once for the batch rather than per operation. Batches that
    // record their own entries (`related:`, `comment added:`) keep them,
    // and the splice route keeps its `batch edit: N operation(s)`
    // vocabulary.
    if body_entry_needed {
        issue.record_change(&at, "body: updated");
    }
    issue.body = body;

    // Delegated supersedes execution (runs alone — the struct is
    // pristine, the links seam re-reads and writes both entities).
    let supersedes_op = ops.iter().enumerate().find_map(|(index, op)| match op {
        ElementOp::SupersedesAdd(inner) => Some((index, true, &inner.target)),
        ElementOp::SupersedesRemove(inner) => Some((index, false, &inner.target)),
        _ => None,
    });
    let mut delegated_ran = false;
    if let Some((index, is_add, edge_target)) = supersedes_op {
        if dry_run {
            slots[index] = Some(ElementOpReport {
                op: if is_add {
                    "supersedes_add"
                } else {
                    "supersedes_remove"
                }
                .to_string(),
                changed: false,
                details: Vec::new(),
                keys: Vec::new(),
                from: None,
                to: None,
            });
        } else {
            let out = if is_add {
                crate::links::issue_supersedes_add(vault, &issue.id, edge_target, version)?
            } else {
                crate::links::issue_supersedes_remove(vault, &issue.id, edge_target, version)?
            };
            let verb = match (is_add, out.changed) {
                (true, true) => "added",
                (true, false) => "already present",
                (false, true) => "removed",
                (false, false) => "no-op",
            };
            slots[index] = Some(ElementOpReport {
                op: if is_add {
                    "supersedes_add"
                } else {
                    "supersedes_remove"
                }
                .to_string(),
                changed: out.changed,
                details: vec![
                    format!("{verb} supersedes edge {} -> {edge_target}", out.id),
                    format!("supersedes: [{}]", out.supersedes.join(", ")),
                    format!("superseded_by: [{}]", out.superseded_by.join(", ")),
                ],
                keys: Vec::new(),
                from: None,
                to: None,
            });
            delegated_ran = true;
        }
    }

    // Delegated deps execution (runs alone — the struct is pristine, the
    // links seam re-reads and writes both entities).
    let deps_op = ops.iter().enumerate().find_map(|(index, op)| match op {
        ElementOp::DepsAdd(inner) => Some((index, true, &inner.target)),
        ElementOp::DepsRemove(inner) => Some((index, false, &inner.target)),
        _ => None,
    });
    if let Some((index, is_add, edge_target)) = deps_op {
        if dry_run {
            slots[index] = Some(ElementOpReport {
                op: if is_add { "deps_add" } else { "deps_remove" }.to_string(),
                changed: false,
                details: Vec::new(),
                keys: Vec::new(),
                from: None,
                to: None,
            });
        } else {
            let out = if is_add {
                crate::links::issue_deps_add(vault, &issue.id, edge_target, version)?
            } else {
                crate::links::issue_deps_remove(vault, &issue.id, edge_target, version)?
            };
            let verb = match (is_add, out.changed) {
                (true, true) => "added",
                (true, false) => "already present",
                (false, true) => "removed",
                (false, false) => "no-op",
            };
            slots[index] = Some(ElementOpReport {
                op: if is_add { "deps_add" } else { "deps_remove" }.to_string(),
                changed: out.changed,
                details: vec![
                    format!("{verb} blocked_by edge {} -> {edge_target}", out.id),
                    format!("blocked_by: [{}]", out.blocked_by.join(", ")),
                    format!("blocks: [{}]", out.blocks.join(", ")),
                ],
                keys: Vec::new(),
                from: None,
                to: None,
            });
            delegated_ran = true;
        }
    }

    // Delegated line-edit execution (runs alone — the unified line seam
    // re-reads the entity and persists through the batch writer: the
    // retired tools' entity-agnostic semantics,
    // protected-range checks included).
    let line_op = ops
        .iter()
        .enumerate()
        .find_map(|(index, op)| op.line_edit_op().map(|edit| (index, op.tag(), edit)));
    if let Some((index, tag, edit)) = line_op {
        if dry_run {
            slots[index] = Some(ElementOpReport {
                op: tag.to_string(),
                changed: false,
                details: Vec::new(),
                keys: Vec::new(),
                from: None,
                to: None,
            });
        } else {
            // The report resolves against the PRE-edit text, so it is
            // built before the seam consumes the op.
            let details = line_report_details(&edit, report_line_target(vault, target, &edit));
            let line_token = if version.is_empty() && edit.insert_anchored() {
                current_version.as_str()
            } else {
                version
            };
            let line_result = line_edit_seam(
                vault,
                &issue_id,
                line_token,
                std::slice::from_ref(&edit),
                include_text,
            )?;
            slots[index] = Some(ElementOpReport {
                op: tag.to_string(),
                changed: line_result.changed,
                details,
                keys: Vec::new(),
                from: None,
                to: None,
            });
            let path = crate::issue::find_issue_path(vault, &issue_id)
                .unwrap_or_else(|_| target.path().to_path_buf());
            return Ok(ElementEditOutcome {
                result: UnifiedEditResult {
                    elements: slots.into_iter().flatten().collect(),
                    ..line_result
                },
                path,
                verification: None,
            });
        }
    }

    let after_text = crate::issue::render_issue(&issue);
    let overall_changed = after_text != before_text;
    // The same produced-text gate and schema/conformance delta the splice
    // issue path enforces (one rule for both seams and both pipelines),
    // under the vault's write mode: the default demotes newly introduced
    // findings to the payload's `warnings`, the strict mode rejects
    // whole-batch (output validation is not attributable to one
    // operation).
    let mut warnings: Vec<crate::warning::Warning> = Vec::new();
    if overall_changed && !delegated_ran {
        let rules = crate::lint::vault_markdown_rules(vault);
        let addressed_spans = element_addressed_spans(&before_text, ops);
        let addressed_titles = element_addressed_titles(&before_text, ops);
        let addressing = crate::edit_batch::ProducedTextAddressing {
            spans: &addressed_spans,
            titles: &addressed_titles,
        };
        warnings = element_artifact_warnings(
            vault,
            target,
            &before_text,
            &after_text,
            &rules,
            &addressing,
        )?;
    }
    if dry_run {
        for op in ops.iter().filter(|op| op.delegated()) {
            warnings.push(delegated_dry_run_warning(vault, target, op.tag()));
        }
    }
    // Persistence: the delegated path already wrote both entities; the
    // struct path persists once through the canonical writer (live) or
    // a direct record append (archived).
    let final_path = if delegated_ran {
        // The links seam wrote both entities; the canonical issue file
        // (when materialized) or the archive record is the target.
        crate::issue::find_issue_path(vault, &issue.id)
            .unwrap_or_else(|_| target.path().to_path_buf())
    } else if dry_run || !overall_changed {
        target.path().to_path_buf()
    } else if archived {
        // Append under the SAME per-archive-path flock acquired at the
        // top (no re-lock). Non-body element ops emit the delta
        // vocabulary; a body edit re-snapshots (a body delta
        // would be as large as a snapshot); a TRASH log always re-snapshots
        // (trash stays full-snapshot-only, the delta machinery
        // skips trash).
        let guard = archive_lock.as_ref().ok_or_else(|| {
            UnifiedEditError::Issues(crate::issue::IssueError::NotFound(
                "archived element op lost its lock guard".to_string(),
            ))
        })?;
        if crate::archive::is_trash_log(&guard.path) {
            crate::archive::append_archive_line_impl(
                vault,
                &guard.path,
                &[crate::archive::archive_line(&issue)?],
            )
            .map(|_report| ())?;
        } else if !body_changed && !applied_deltas.is_empty() {
            let lines = applied_deltas
                .iter()
                .map(|action| crate::archive::delta_line(&issue.id, &at, action))
                .collect::<Result<Vec<_>, _>>()?;
            crate::archive::append_archive_line_impl(vault, &guard.path, &lines)
                .map(|_report| ())?;
        } else {
            crate::archive::append_archive_line_impl(
                vault,
                &guard.path,
                &[crate::archive::archive_line(&issue)?],
            )
            .map(|_report| ())?;
        }
        guard.path.clone()
    } else {
        crate::issue::write_issue_checked(vault, &issue, &cas_token)?
    };

    // Read-back contract: the token of the persisted state (or the
    // current token for dry runs / no-ops).
    let final_version = if dry_run || (!overall_changed && !delegated_ran) {
        current_version
    } else {
        crate::issue::read_issue(vault, &issue.id)?.version()
    };
    let final_text = if delegated_ran && !dry_run {
        crate::issue::render_issue(&crate::issue::read_issue(vault, &issue.id)?)
    } else {
        after_text
    };

    let bounded = crate::warning::BoundedWarnings::new(warnings);
    Ok(ElementEditOutcome {
        result: UnifiedEditResult {
            target: target.kind(),
            text: Some(final_text),
            text_omitted: false,
            version: final_version,
            changed: overall_changed || delegated_ran,
            operation_count: ops.len(),
            kinds: ops
                .iter()
                .map(|op| UnifiedEditKind::from(op.edit_kind()))
                .collect(),
            ops: verdicts,
            history_entry: None,
            dry_run,
            match_kind: crate::line_edit::MatchKind::Exact,
            similarity: None,
            verify_hint: None,
            did_heal: false,
            verify: Vec::new(),
            elements: slots.into_iter().flatten().collect(),
            reparse_ok: true,
            new_lint_findings: 0,
            links_resolved: 0,
            links_broken: 0,
            links_verified: false,
            warnings: bounded.warnings,
            warnings_count: bounded.count,
            warnings_truncated: bounded.truncated,
            advisories: Vec::new(),
            target_display_path: Some(crate::graph::vault_relative_path(vault, &final_path)),
        }
        .with_edit_verification(
            vault,
            &crate::graph::vault_relative_path(vault, &final_path),
            &before_text,
            crate::edit_ops::SpanOwnership::for_context(target.protection_context(vault)),
        )
        .apply_text_policy(include_text),
        path: final_path,
        verification: None,
    })
}

/// Best-effort resolution of a delegated line op's target address
/// against the entity's CURRENT (pre-edit) text: the
/// 1-based line for the delegated report. `None` when the resolution
/// will fail — the failure halves then travel on the line seam's own
/// verdicts instead of being duplicated here.
fn report_line_target(
    vault: &crate::vault::Vault,
    target: &Target,
    edit: &LineEditOp,
) -> Option<usize> {
    let (anchor, line) = match &edit.kind {
        LineEditKind::Insert { anchor, line, .. }
        | LineEditKind::Replace { anchor, line }
        | LineEditKind::Remove { anchor, line } => (anchor.as_deref(), *line),
    };
    crate::edit_batch::Snapshot::read(vault, target)
        .ok()
        .and_then(|snapshot| {
            crate::line_edit::resolve_line_tolerant(snapshot.text(), anchor, line).ok()
        })
        .map(|resolved| resolved.line)
}

/// The delegated line-op report: the exact phrases the CLI porcelain
/// prints (`inserted line(s) after|before` / `replaced line` /
/// `removed line`) plus the resolved target line when the tolerant
/// cascade agreed.
fn line_report_details(edit: &LineEditOp, resolved: Option<usize>) -> Vec<String> {
    let verb = match edit.kind {
        LineEditKind::Insert { before, .. } => {
            if before {
                "inserted line(s) before"
            } else {
                "inserted line(s) after"
            }
        }
        LineEditKind::Replace { .. } => "replaced line",
        LineEditKind::Remove { .. } => "removed line",
    };
    let mut details = vec![verb.to_string()];
    if let Some(line) = resolved {
        details.push(format!("resolved to line {line}"));
    }
    details
}

/// Per-operation stale verdicts rendered from the seam's typed outcome
/// (the per-op verdict shape): one failing verdict per input operation, carrying
/// the seam's reason and recovery suggestion.
/// The stale/required per-op verdict set with the typed class stamped on
/// its envelope (the class carrier — the verdicts themselves stay
/// the frozen wire shape).
fn stale_rejection(
    total: usize,
    precondition: &crate::mutation::PreconditionError,
) -> UnifiedEditError {
    let mut rejection = UnifiedEditRejection::from(verdicts_stale(total, precondition));
    rejection.class = Some(precondition.class().to_string());
    UnifiedEditError::Rejected(rejection)
}

fn verdicts_stale(
    total: usize,
    precondition: &crate::mutation::PreconditionError,
) -> Vec<OpVerdict> {
    (0..total)
        .map(|index| {
            OpVerdict::fail(
                index,
                EditKind::Update,
                precondition.reason(),
                precondition.suggestion(),
            )
        })
        .collect()
}

/// Map a checked-write failure onto the shared unified-edit vocabulary:
/// a pre-write stale hit keeps the typed whole-batch precondition shape,
/// everything else is a doc-domain failure.
#[must_use]
fn stale_write_error(error: crate::doc::DocError) -> UnifiedEditError {
    match error {
        crate::doc::DocError::Precondition(precondition) => {
            UnifiedEditError::Precondition(precondition)
        }
        other => UnifiedEditError::Docs(other),
    }
}

/// Translate every unified operation into the batch model. A malformed
/// op (contradictory/missing selectors) fails its own verdict while the
/// surviving operations are still fully classified against the snapshot
/// coordinates, so one rejection reports everything wrong at once.
fn build_batch(
    snapshot: &Snapshot,
    request: &UnifiedEditRequest,
) -> Result<EditBatch, UnifiedEditError> {
    let mut verdicts = Vec::with_capacity(request.operations.len());
    let mut operations = Vec::with_capacity(request.operations.len());
    for (index, op) in request.operations.iter().enumerate() {
        match op.to_edit_operation() {
            Ok(converted) => {
                operations.push(converted);
                verdicts.push(OpVerdict::pass(index, op.kind.into()));
            }
            Err(failure) => verdicts.push(OpVerdict::fail(
                index,
                op.kind.into(),
                failure.reason,
                failure.suggestion,
            )),
        }
    }
    if verdicts.iter().any(|verdict| !verdict.ok) {
        // Classify the surviving operations so the report is complete.
        let classified = classify_batch(snapshot, &operations);
        for (verdict, sub) in verdicts
            .iter_mut()
            .filter(|verdict| verdict.ok)
            .zip(classified)
        {
            let index = verdict.op;
            *verdict = OpVerdict { op: index, ..sub };
        }
        return Err(UnifiedEditError::Rejected(verdicts.into()));
    }
    Ok(EditBatch::new(request.version.clone(), operations))
}

/// The target-selection syntax of the legacy line seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineEditKind {
    /// Insert the content after (or, with `before`, before) the target
    /// line.
    Insert {
        /// Unique anchor substring of the target line.
        anchor: Option<String>,
        /// 1-based line number of the target line.
        line: Option<usize>,
        /// Insert before instead of after.
        before: bool,
    },
    /// Replace the target line's full content.
    Replace {
        /// Unique anchor substring of the target line.
        anchor: Option<String>,
        /// 1-based line number of the target line.
        line: Option<usize>,
    },
    /// Remove the target line entirely.
    Remove {
        /// Unique anchor substring of the target line.
        anchor: Option<String>,
        /// 1-based line number of the target line.
        line: Option<usize>,
    },
}

/// One legacy line edit (the `doc line` shape).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineEditOp {
    /// The edit kind and target-selection syntax.
    pub kind: LineEditKind,
    /// Replacement or insertion payload (ignored by remove).
    pub text: String,
}

impl LineEditOp {
    /// Whether this op is an ANCHORED insert (the relaxed
    /// form): the anchor carries the operation's own intent, so the
    /// whole-file token is optional. A line-number-only insert is the
    /// coordinate-splice form and stays mandatory.
    #[must_use]
    pub const fn insert_anchored(&self) -> bool {
        match &self.kind {
            LineEditKind::Insert { anchor, .. } => anchor.is_some(),
            _ => false,
        }
    }

    /// Construct an insert-after edit.
    #[must_use]
    pub fn insert_after(
        anchor: Option<String>,
        line: Option<usize>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            kind: LineEditKind::Insert {
                anchor,
                line,
                before: false,
            },
            text: text.into(),
        }
    }

    /// Construct an insert-before edit.
    #[must_use]
    pub fn insert_before(
        anchor: Option<String>,
        line: Option<usize>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            kind: LineEditKind::Insert {
                anchor,
                line,
                before: true,
            },
            text: text.into(),
        }
    }

    /// Construct a replace edit.
    #[must_use]
    pub fn replace(anchor: Option<String>, line: Option<usize>, text: impl Into<String>) -> Self {
        Self {
            kind: LineEditKind::Replace { anchor, line },
            text: text.into(),
        }
    }

    /// Construct a remove edit.
    #[must_use]
    pub const fn remove(anchor: Option<String>, line: Option<usize>) -> Self {
        Self {
            kind: LineEditKind::Remove { anchor, line },
            text: String::new(),
        }
    }
}

/// Apply one legacy line edit through the protected-range-aware
/// machinery using the caller's version token.
///
/// This is the single-operation convenience for the CLI wrapper
/// (`doc line`). The caller must provide the target's current version
/// token; the canonical persist path re-reads the bytes under the target
/// lock, so a stale caller snapshot surfaces as a stale version.
///
/// # Errors
///
/// The same errors as [`line_edit`].
pub fn line_edit_with_op(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    op: LineEditOp,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    let outcome = line_edit(vault, reference, version, &[op]);
    // The CLI `doc line` faces ride this seam and emit the same bounded
    // per-call event ("one bounded event per edit call"
    // holds on both edit seams); rejections classify as match_kind
    // `none`, and the unresolvable-target event reports `unknown`.
    // The shared classifier reads both the typed precondition
    // fold and the class-stamped per-op rejection envelope.
    let doc_type = crate::target::resolve(vault, reference).map_or_else(
        |_| "unknown".to_string(),
        |target| target.kind().wire_name().to_string(),
    );
    let _ = crate::telemetry::edit_outcome_classified("edit", &doc_type, outcome.as_ref());
    outcome
}

/// Validate a caller's version against a snapshot — the cheap typed
/// preflight for single-op callers that must reject a stale token
/// before unrelated resolution work, through the ONE policy seam
/// ([`crate::mutation::check`]). The batch surfaces (`edit`,
/// [`line_edit`]) diagnose staleness per operation instead;
/// this helper stays for the single-op seams.
///
/// # Errors
///
/// Returns [`UnifiedEditError::Precondition`] with the typed class, the
/// current token, and the named recovery call when the caller's version
/// is absent or does not match the snapshot.
pub fn validate_version(
    snapshot: &Snapshot,
    expected_version: &str,
) -> Result<(), UnifiedEditError> {
    crate::mutation::check(
        snapshot.version(),
        Some(expected_version),
        &snapshot.recovery_target(),
    )
    .map_err(UnifiedEditError::from)
}

/// Apply one or more legacy line edits through the protected-range-aware
/// machinery (the wrapper conversion).
///
/// The anchor/line syntax is resolved against the snapshot's frozen
/// lines through the deterministic tolerant cascade: exact,
/// then whitespace-normalized, then bounded similarity. The resolved
/// line becomes a 1-based `Lines` operation in the batch coordinate
/// system, so every protected-range check the versioned batch enforces
/// applies — a managed History entry or a managed frontmatter field
/// addressed by a line number (or an anchor that lands on one) is
/// rejected loudly, exactly as the batch would reject it.
///
/// Every edit is classified before any write: a stale token
/// fails each operation's verdict with a re-read suggestion before any
/// anchor is resolved, and an anchor miss fails only its own verdict —
/// the rejection carries one structured verdict per input operation and
/// writes nothing.
///
/// A tolerant (whitespace or similarity) resolution surfaces its match
/// class, the similarity score, and the `verify the edit` hint on the
/// result, and runs the deterministic re-parse/lint verification
/// (HEJ-Robust) — the `verify` findings of the resulting text. The
/// exact-only `doc line` contract a caller needs stays available via
/// [`crate::line_edit::resolve_line`] (unchanged legacy seam).
///
/// # Errors
///
/// [`UnifiedEditError::Rejected`] for stale tokens and per-operation
/// anchor failures (unresolvable/ambiguous anchors, out-of-range lines,
/// an anchor/line mismatch, an over-limit tolerant input, blank-line
/// guard hits); [`UnifiedEditError::Line`] stays for callers of the
/// single-shot resolve seam; the unified edit errors for target, whole-
/// batch, and persistence failures.
pub fn line_edit(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    edits: &[LineEditOp],
) -> Result<UnifiedEditResult, UnifiedEditError> {
    // The public line seam IS the CLI porcelain (its `--json` output
    // carries the full document — the text-primary transport), so it
    // applies `include_text: true` by default; the element-op fold calls
    // [`line_edit_seam`] with the caller's policy instead.
    line_edit_seam(vault, reference, version, edits, true)
}

/// The policy-taking body of the line seam: `include_text` decides
/// whether the resulting document rides the result.
fn line_edit_seam(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    edits: &[LineEditOp],
    include_text: bool,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    let target = crate::target::resolve(vault, reference)?;
    let snapshot = Snapshot::read(vault, &target)?;
    // Version gate first: staleness is diagnosed per
    // operation before any anchor is resolved, through the ONE policy
    // seam. With no edits there is no operation to attribute the
    // staleness to, so the typed whole-batch precondition carries it
    // instead of an empty rejection (mirrors apply_batch_with_rules).
    //
    // The ANCHORED `line_insert` class is relaxed — an
    // absent token mints the internal in-call CAS token (the snapshot's
    // own token), so the write still CASes against the bytes the lock
    // re-reads; a SUPPLIED token passes through and is compared. Every
    // other line op (replace/remove, the line-number insert address) is
    // the coordinate-splice/mandatory class and keeps the typed
    // `precondition_required` outcome. This is the ONE seat for the
    // class decision on the line surface (the element pipeline threads
    // the snapshot token before calling it; the CLI porcelain arrives
    // here with the caller's raw token).
    let all_anchored_inserts = !edits.is_empty() && edits.iter().all(LineEditOp::insert_anchored);
    let effective = if version.is_empty() && all_anchored_inserts {
        snapshot.version().to_string()
    } else {
        version.to_string()
    };
    if let Err(error) = crate::mutation::check(snapshot.version(), Some(&effective), reference) {
        if edits.is_empty() {
            return Err(UnifiedEditError::Precondition(error));
        }
        // The typed class rides the envelope so the
        // line seam's rejection reaches the class counters.
        return Err(stale_rejection(edits.len(), &error).with_rejection_version(snapshot.version()));
    }
    let mut resolved = Vec::with_capacity(edits.len());
    let mut verdicts = Vec::with_capacity(edits.len());
    let mut operations = Vec::with_capacity(edits.len());
    for (index, op) in edits.iter().enumerate() {
        match op_to_line_operation(&snapshot, op, &mut resolved) {
            Ok(converted) => {
                operations.push(converted);
                verdicts.push(OpVerdict::pass(index, line_op_kind(op)));
            }
            Err(error) => {
                let (reason, suggestion) = line_failure(&error);
                verdicts.push(OpVerdict::fail(index, line_op_kind(op), reason, suggestion));
            }
        }
    }
    if verdicts.iter().any(|verdict| !verdict.ok) {
        // Classify the surviving operations so the report is complete.
        let classified = classify_batch(&snapshot, &operations);
        for (verdict, sub) in verdicts
            .iter_mut()
            .filter(|verdict| verdict.ok)
            .zip(classified)
        {
            let index = verdict.op;
            *verdict = OpVerdict { op: index, ..sub };
        }
        return Err(
            UnifiedEditError::Rejected(verdicts.into()).with_rejection_version(snapshot.version())
        );
    }
    let batch = EditBatch::new(effective, operations);
    let mut result: UnifiedEditResult = apply_batch_to_target(vault, &snapshot, &batch)?.into();
    result.target_display_path = Some(crate::graph::vault_relative_path(vault, snapshot.path()));
    // A tolerant resolution classifies the whole result (the most
    // approximate class among the operations — the caller must verify
    // whatever matched approximately). The result text is the
    // post-apply text, which the HEJ-Robust verification re-parses.
    let rank = |kind: crate::line_edit::MatchKind| match kind {
        crate::line_edit::MatchKind::Exact => 0,
        crate::line_edit::MatchKind::Whitespace => 1,
        crate::line_edit::MatchKind::Similarity => 2,
        // Reserved healing arm — never produced by the cascade, ranked
        // most approximate so a mixed batch verifies.
        crate::line_edit::MatchKind::Healed => 3,
    };
    let best = resolved
        .iter()
        .map(|line| line.kind)
        .max_by_key(|kind| rank(*kind));
    if let Some(kind) = best {
        result = result.with_match(kind);
    }
    let resolved = resolved.into_iter().find(|line| line.kind.is_approximate());
    if let Some(resolved) = resolved {
        if resolved.kind == crate::line_edit::MatchKind::Similarity {
            result.similarity = resolved.similarity_score();
        }
        let verify_text = result.text.clone().unwrap_or_default();
        result = result.with_verify(
            &verify_text,
            crate::edit_ops::SpanOwnership::for_context(snapshot.protection_context()),
        );
    }
    result = result.with_edit_verification(
        vault,
        &crate::graph::vault_relative_path(vault, snapshot.path()),
        snapshot.text(),
        crate::edit_ops::SpanOwnership::for_context(snapshot.protection_context()),
    );
    Ok(result.apply_text_policy(include_text))
}

/// `search_replace`: the prose-level fast-follow edit.
/// Replace a UNIQUE anchor string in the versioned snapshot with
/// `replacement`, atomically, through the protected-range machinery.
///
/// Contract (fast-follow, not a reconsideration of the range-first Q15):
///
/// - the anchor resolves exact-first, then the whitespace/similarity
///   tolerant tier — never silently fuzzy;
/// - uniqueness is enforced server-side: an anchor matching several
///   lines (or none) is a loud per-op rejection whose verdicts carry
///   the closest-line recovery suggestions and the target's current
///   version for retry;
/// - the mandatory version token is validated before any
///   anchor resolution, through the ONE policy seam in the line seam
///   ([`line_edit`] — `search_replace` carries no check of its own); a
///   stale token rejects with per-op verdicts;
/// - protected-range guards apply: an anchor inside a managed
///   History/Comments section or managed frontmatter is rejected, never
///   edited;
/// - the result is the full verification report.
///
/// This is the PROSE fallback for imported/runbook-like bodies;
/// bookkeeping documents remain structure-first (section/table/wikilink
/// ops stay primary). Structural canonical semantics are
/// never altered: the op is a single unique-line replace.
///
/// This is the token-bound DEFAULT (`search_replace` keeps the
/// expect-version token mandatory by default). The anchor-only
/// opt-out lives in [`search_replace_anchor_only`].
///
/// With `dry_run` the call rejects loudly with the op-0 rejection
/// envelope carrying the target's current version: the prose fast-follow
/// applies only through the single-op line seam.
///
/// # Errors
///
/// The errors of [`line_edit`] (per-op rejections with verdicts and
/// suggestions), plus a loud rejection for an empty anchor and the
/// dry-run rejection.
pub fn search_replace(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    anchor: &str,
    replacement: &str,
    dry_run: bool,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    search_replace_with_text_policy(
        vault,
        reference,
        version,
        anchor,
        replacement,
        dry_run,
        true,
    )
}

/// [`search_replace`] with the caller's response text policy: the MCP
/// `edit` tool threads its `include_text` here (the fast-follow seam had
/// hardcoded the text on). [`search_replace`] is the `true` default —
/// the CLI porcelain's "the document IS the output" contract.
///
/// # Errors
///
/// The errors of [`search_replace`].
pub fn search_replace_with_text_policy(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    anchor: &str,
    replacement: &str,
    dry_run: bool,
    include_text: bool,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    search_replace_with_class(
        vault,
        reference,
        version,
        anchor,
        replacement,
        dry_run,
        crate::mutation::GuardClass::Mandatory,
        include_text,
    )
}

/// `search_replace` with the anchor-only opt-out: with no token, the
/// live unique anchor is the ONLY freshness
/// carrier; a supplied token is still compared and enforced.
///
/// The opt-out knowingly gives up whole-file freshness for the call
/// The operation replaces only the matched region, so the
/// trade is a semantic-dependency risk, never a data-loss risk. Exact-
/// first matching stays; an ambiguous or missing anchor is a hard
/// reject with the named recovery; the write still CASes against the
/// bytes the write boundary re-reads (the internal in-call CAS-RMW
/// binds the write to the live snapshot token), so a concurrent writer
/// that lands in the window surfaces as a loud stale rejection.
///
/// # Errors
///
/// The errors of [`search_replace`]; with no token, the anchor
/// resolution itself is the check.
pub fn search_replace_anchor_only(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    anchor: &str,
    replacement: &str,
    dry_run: bool,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    search_replace_anchor_only_with_text_policy(
        vault,
        reference,
        version,
        anchor,
        replacement,
        dry_run,
        true,
    )
}

/// [`search_replace_anchor_only`] with the caller's response text
/// policy (the MCP `edit` tool threads `include_text` through the
/// anchor-only opt-out too).
///
/// # Errors
///
/// The errors of [`search_replace_anchor_only`].
pub fn search_replace_anchor_only_with_text_policy(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    anchor: &str,
    replacement: &str,
    dry_run: bool,
    include_text: bool,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    search_replace_with_class(
        vault,
        reference,
        version,
        anchor,
        replacement,
        dry_run,
        crate::mutation::GuardClass::AnchorOnly,
        include_text,
    )
}

/// The class-taking body of the `search_replace` seam: the ONE
/// seat for the guard-class decision, the counters, and the
/// bounded outcome event.
#[expect(
    clippy::too_many_arguments,
    reason = "the seam threads the caller's version, prose payload, dry-run flag, guard class, and text policy in one call"
)]
fn search_replace_with_class(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    anchor: &str,
    replacement: &str,
    dry_run: bool,
    class: crate::mutation::GuardClass,
    include_text: bool,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    use crate::telemetry::{
        SearchReplaceClass, SearchReplaceFault, search_replace_call, search_replace_fault,
    };
    let pilot_class = SearchReplaceClass::of(class);
    // The doc_type is the bounded target-kind token (best effort, the
    // telemetry convention); the counters and the outcome event share it.
    let doc_type = crate::target::resolve(vault, reference).map_or_else(
        |_| "unknown".to_string(),
        |target| target.kind().wire_name().to_string(),
    );
    let outcome = search_replace_classified(
        vault,
        reference,
        version,
        anchor,
        replacement,
        dry_run,
        class,
        include_text,
    );

    // Instrumentation: the per-class counters (the telemetry feed).
    search_replace_call(pilot_class);
    if let Err(error) = &outcome {
        let fault = search_replace_fault_of(error);
        if let Some(fault) = fault {
            search_replace_fault(pilot_class, fault);
            // The stale false-reject class: a stale precondition
            // rejection whose unique anchor still resolves clean
            // against the live bytes — the whole-file false reject the
            // anchor-only opt-out removes (the mechanical definition,
            // identical on both classes so the S3 rates compare).
            if fault == SearchReplaceFault::Stale
                && anchor_resolves_clean_uniquely(vault, reference, anchor)
            {
                search_replace_fault(pilot_class, SearchReplaceFault::FalseReject);
            }
        }
    }

    // One bounded local telemetry event per call, the
    // same classifier the other edit seams use (a typed precondition
    // rejection carries its class token; everything else is the explicit
    // `match_kind: "none"` outcome).
    let _ = crate::telemetry::edit_outcome_classified(
        "edit",
        &doc_type,
        outcome.as_ref().map_err(|error| error as &UnifiedEditError),
    );
    outcome
}

/// The fault token of a `search_replace` rejection, when the rejection
/// carries one of the bounded anchor-resolution classes.
fn search_replace_fault_of(
    error: &UnifiedEditError,
) -> Option<crate::telemetry::SearchReplaceFault> {
    use crate::telemetry::SearchReplaceFault;
    let UnifiedEditError::Rejected(rejection) = error else {
        return None;
    };
    let reason = rejection
        .ops
        .iter()
        .find(|verdict| !verdict.ok)
        .and_then(|verdict| verdict.reason.as_deref())
        .unwrap_or(rejection.error.as_str());
    if reason.contains("matches no line") {
        Some(SearchReplaceFault::AnchorMiss)
    } else if reason.contains("ambiguous anchor") {
        Some(SearchReplaceFault::Ambiguity)
    } else if rejection.class.as_deref() == Some(crate::mutation::FAILED_CLASS) {
        Some(SearchReplaceFault::Stale)
    } else {
        None
    }
}

/// Whether the anchor still resolves cleanly to ONE line against the
/// target's live bytes (the false-reject probe: the caller's rejection
/// was freshness-only, the edit itself would land).
fn anchor_resolves_clean_uniquely(
    vault: &crate::vault::Vault,
    reference: &str,
    anchor: &str,
) -> bool {
    crate::target::resolve(vault, reference)
        .ok()
        .and_then(|target| Snapshot::read(vault, &target).ok())
        .and_then(|snapshot| {
            crate::line_edit::resolve_line_tolerant(snapshot.text(), Some(anchor), None).ok()
        })
        .is_some_and(|resolved| resolved.kind == crate::line_edit::MatchKind::Exact)
}

/// The applying body: the class decides the version gate (a supplied
/// token is always enforced; absence is a rejection for the mandatory
/// class and an anchor-resolution path for the opted-in one), the rest
/// is the shared line seam. A `dry_run` call rejects before anchor
/// resolution and token checks with the op-0 rejection envelope carrying
/// the target's current version.
#[expect(
    clippy::too_many_arguments,
    reason = "the applying seam threads the caller's version, prose payload, dry-run flag, guard class, and text policy in one call"
)]
fn search_replace_classified(
    vault: &crate::vault::Vault,
    reference: &str,
    version: &str,
    anchor: &str,
    replacement: &str,
    dry_run: bool,
    class: crate::mutation::GuardClass,
    include_text: bool,
) -> Result<UnifiedEditResult, UnifiedEditError> {
    if dry_run {
        let target = crate::target::resolve(vault, reference)?;
        let snapshot = Snapshot::read(vault, &target)?;
        return Err(UnifiedEditError::from(EditBatchError::Rejected {
            verdicts: vec![OpVerdict::fail(
                0,
                EditKind::Update,
                "dry_run is not supported for search_replace (the prose fast-follow applies through \
                 the single-op line seam)",
                "drop dry_run to apply the replacement, or use a coordinate splice or element op \
                 for a simulated edit",
            )],
        })
        .with_rejection_version(snapshot.version()));
    }
    if anchor.is_empty() {
        return Err(UnifiedEditError::from(EditBatchError::Rejected {
            verdicts: vec![OpVerdict::fail(
                0,
                EditKind::Update,
                "search_replace needs a non-empty anchor (an empty span would match nothing"
                    .to_string(),
                "provide the exact anchor text to find".to_string(),
            )],
        }));
    }
    // The token the line seam receives. The mandatory class passes the
    // caller's token through verbatim (absence rejects typed there).
    // The anchor-only class mints the effective token from the LIVE
    // snapshot when the caller supplied none — the internal in-call
    // CAS-RMW shape: the write is bound to the bytes the
    // write boundary re-reads, so a concurrent writer surfaces as a
    // loud stale rejection; a SUPPLIED token passes through and is
    // still enforced.
    let effective = if class == crate::mutation::GuardClass::AnchorOnly
        && crate::mutation::sent_token_of(version).is_none()
    {
        let target = crate::target::resolve(vault, reference)?;
        let snapshot = Snapshot::read(vault, &target)?;
        snapshot.version().to_string()
    } else {
        version.to_string()
    };
    let op = LineEditOp::replace(Some(anchor.to_string()), None, replacement.to_string());
    line_edit_seam(vault, reference, &effective, &[op], include_text)
}

/// Convert a legacy line edit operation into a batch operation over
/// snapshot coordinates, recording the tolerant resolution
/// into `resolved` (the [`ResolvedLine`] of every operation that used
/// the anchor/line syntax). Resolution failures are returned so the
/// caller can classify them per operation.
fn op_to_line_operation(
    snapshot: &Snapshot,
    op: &LineEditOp,
    resolved: &mut Vec<crate::line_edit::ResolvedLine>,
) -> Result<EditOperation, LineEditError> {
    match &op.kind {
        LineEditKind::Insert {
            anchor,
            line,
            before,
        } => {
            let target_line =
                crate::line_edit::resolve_line_tolerant(snapshot.text(), anchor.as_deref(), *line)?;
            let cursor = if *before {
                target_line.line
            } else {
                target_line.line + 1
            };
            resolved.push(target_line);
            Ok(EditOperation {
                kind: EditKind::Insert,
                target: EditTarget::Lines {
                    start: cursor,
                    end: cursor,
                },
                text: op.text.clone(),
            })
        }
        LineEditKind::Replace { anchor, line } => {
            let target_line =
                crate::line_edit::resolve_line_tolerant(snapshot.text(), anchor.as_deref(), *line)?;
            resolved.push(target_line);
            Ok(EditOperation {
                kind: EditKind::Update,
                target: EditTarget::Lines {
                    start: target_line.line,
                    end: target_line.line,
                },
                text: op.text.clone(),
            })
        }
        LineEditKind::Remove { anchor, line } => {
            let target_line =
                crate::line_edit::resolve_line_tolerant(snapshot.text(), anchor.as_deref(), *line)?;
            resolved.push(target_line);
            Ok(EditOperation {
                kind: EditKind::Delete,
                target: EditTarget::Lines {
                    start: target_line.line,
                    end: target_line.line,
                },
                text: String::new(),
            })
        }
    }
}

/// The batch kind of a legacy line edit (the verdict's operation
/// identity).
const fn line_op_kind(op: &LineEditOp) -> EditKind {
    match op.kind {
        LineEditKind::Insert { .. } => EditKind::Insert,
        LineEditKind::Replace { .. } => EditKind::Update,
        LineEditKind::Remove { .. } => EditKind::Delete,
    }
}

/// Map an anchor-resolution failure onto its verdict halves: what went
/// wrong and how to recover. The recovery halves carry the structured
/// closest-line suggestions when the failure carries them:
/// the scored candidates render into the suggestion text so the batch
/// path is self-correcting too — the verdict SHAPE is unchanged.
fn line_failure(error: &LineEditError) -> (String, String) {
    match error {
        LineEditError::MissingTarget => (
            "neither an anchor nor a line number was given".to_string(),
            "provide an anchor substring or a 1-based line number".to_string(),
        ),
        LineEditError::AnchorNotFound { anchor, .. } => (
            format!("anchor {anchor:?} matches no line"),
            anchor_recovery_text(error),
        ),
        LineEditError::AmbiguousAnchor { anchor, candidates, hint } => {
            let listed = candidates
                .iter()
                .map(|candidate| format!("{}: {:?}", candidate.line, candidate.content))
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!(
                    "ambiguous anchor {anchor:?} matches {} lines (candidates: {listed})",
                    candidates.len()
                ),
                // The reason half lists the candidates; the recovery half
                // carries ONLY the hint — appending the list here rendered
                // every candidate twice in one verdict (review P3).
                (*hint).to_string(),
            )
        }
        LineEditError::LineOutOfRange { line, total } => (
            format!("line {line} is outside 1..={total}"),
            format!("read the target first and use lines within 1..={total}"),
        ),
        LineEditError::AnchorLineMismatch {
            anchor,
            line,
            anchor_line,
        } => (
            format!(
                "anchor {anchor:?} resolves to line {anchor_line}, not line {line}"
            ),
            "make the anchor and the line number address the same line, or drop one of them"
                .to_string(),
        ),
        LineEditError::BlankSeparationGuard { line, detail } => (
            format!(
                "the edit would break the blank-line separation at line {line} ({detail})"
            ),
            "keep the blank line separating fenced blocks, lists, and tables from adjacent content; pick a different target line".to_string(),
        ),
        LineEditError::AnchorOutOfBounds {
            used,
            limit,
            limit_kind,
        } => (
            format!(
                "tolerant-match input exceeds its bound ({limit_kind:?}: {used} > {limit})"
            ),
            "shorten the anchor or edit the document in smaller pieces".to_string(),
        ),
    }
}

/// The recovery suggestion text for an anchor-not-found failure
/// — the base advice, the scored closest lines when the
/// size guard allowed the scan (or the explicit skip note when it did
/// not), and the next action.
fn anchor_recovery_text(error: &LineEditError) -> String {
    let Some(suggestion) = error.edit_failure_suggestion("edit") else {
        return "re-read the target and copy an exact substring unique to one line".to_string();
    };
    let mut text = "re-read the target and copy an exact substring unique to one line".to_string();
    if !suggestion.candidates.is_empty() {
        text.push_str(" — closest: ");
        text.push_str(&suggestion.render_candidates());
    }
    if let Some(note) = suggestion.note {
        let _ = write!(text, " — {note}");
    }
    let _ = write!(text, " — {}", suggestion.next_action);
    text
}

/// The canonical path of a resolved target.
///
/// # Errors
///
/// The same errors as [`crate::target::resolve`].
pub fn resolve_path(vault: &crate::vault::Vault, reference: &str) -> Result<PathBuf, TargetError> {
    crate::target::resolve(vault, reference).map(|target| target.path().to_path_buf())
}

/// The target kind of a resolved reference (a cheap pre-read query used
/// by help and diagnostics).
///
/// # Errors
///
/// The same errors as [`crate::target::resolve`].
pub fn kind_of(vault: &crate::vault::Vault, reference: &str) -> Result<TargetKind, TargetError> {
    crate::target::resolve(vault, reference).map(|target| target.kind())
}

// ---------------------------------------------------------------------------
// Unified element listing
// ---------------------------------------------------------------------------

/// The view of an [elements] call: the map kind catalogue plus the six element kinds a target's body carries — code blocks, details blocks, links, wikilinks, related entries, and subtasks. The wire values are stable lowercase tags — renames are breaking changes. Frontmatter is deliberately NOT an element kind: frontmatter reads absorb into the read tool's meta view, and the supersedes and dependency edges are read there (the edge lists) or through the read tool's graph views (typed edges).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[expect(
    rustdoc::invalid_html_tags,
    reason = "model-facing schema text is plain prose; angle-bracket examples are literal text"
)]
pub enum ElementView {
    /// The target-scoped kind catalogue: the element kinds the resolved target serves, each with its section scoping. Whole-entity, windowless, and tiny: a positive limit/offset has no effect on it, while limit: 0 rejects loudly on every view.
    Map,
    /// Fenced code blocks (docs only).
    Codeblock,
    /// Top-level <details> blocks (docs only).
    Details,
    /// Markdown links of one section (docs only; section-scoped).
    Link,
    /// Wikilinks of one section (docs only; section-scoped).
    Wikilink,
    /// ## Related entries (docs AND issues).
    // A doc comment starting with `##` is parsed by schemars as a Markdown
    // heading (a title, not a description); pin the plain-prose description.
    #[schemars(title = "", description = "## Related entries (docs AND issues).")]
    Related,
    /// The ## Subtasks checklist (issues only).
    Subtask,
}

impl ElementView {
    /// The stable lowercase wire tag of this view.
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Map => "map",
            Self::Codeblock => "codeblock",
            Self::Details => "details",
            Self::Link => "link",
            Self::Wikilink => "wikilink",
            Self::Related => "related",
            Self::Subtask => "subtask",
        }
    }

    /// Whether the resolved target kind serves this view (the `edit`
    /// seam's `supports()` convention, read side). Docs serve the five
    /// doc-legal kinds and the `map` catalogue; issues (live or
    /// archived) serve `related`, `subtask`, and `map`; plain Markdown
    /// serves nothing.
    #[must_use]
    pub const fn supports(self, kind: TargetKind) -> bool {
        match kind {
            TargetKind::ImportedDoc => matches!(
                self,
                Self::Map
                    | Self::Codeblock
                    | Self::Details
                    | Self::Link
                    | Self::Wikilink
                    | Self::Related
            ),
            TargetKind::LiveIssue | TargetKind::ArchivedIssue => {
                matches!(self, Self::Map | Self::Related | Self::Subtask)
            }
            TargetKind::PlainMarkdown => false,
        }
    }

    /// Whether this view scans the whole entity (`true`) or a named
    /// section (`false` — the link/wikilink pair, the only
    /// section-scoped views).
    #[must_use]
    pub const fn whole_entity(self) -> bool {
        !matches!(self, Self::Link | Self::Wikilink)
    }
}

impl<'de> serde::Deserialize<'de> for ElementView {
    /// The view set is flat and closed; the retired values and unknown
    /// values reject with the successor that owns the capability, never
    /// a bare unknown-variant list.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        match value.as_str() {
            "map" => Ok(Self::Map),
            "codeblock" => Ok(Self::Codeblock),
            "details" => Ok(Self::Details),
            "link" => Ok(Self::Link),
            "wikilink" => Ok(Self::Wikilink),
            "related" => Ok(Self::Related),
            "subtask" => Ok(Self::Subtask),
            "comment" => Err(serde::de::Error::custom(
                "the element view comment retired — comments are served by the comments \
                 tool (comments {op: list|show}); the element views are map, codeblock, \
                 details, link, wikilink, related, subtask",
            )),
            "supersedes" => Err(serde::de::Error::custom(
                "the element view supersedes retired — supersede edges are served by the \
                 read tool (read view=meta for the frontmatter inventory; \
                 read view=neighbors or read view=path for typed edges); the element \
                 views are map, codeblock, details, link, wikilink, related, subtask",
            )),
            "deps" => Err(serde::de::Error::custom(
                "the element view deps retired — dependency edges are served by the read \
                 tool (read view=meta for the frontmatter inventory; read view=neighbors \
                 or read view=path for typed edges); the element views are map, codeblock, \
                 details, link, wikilink, related, subtask",
            )),
            other => Err(serde::de::Error::custom(format!(
                "unknown element view {other}; the element views are map, codeblock, \
                 details, link, wikilink, related, subtask"
            ))),
        }
    }
}

/// One listed element, tagged by its kind: each variant carries exactly
/// the fields its kind serves.
#[derive(Debug, Clone, PartialEq, serde::Serialize, schemars::JsonSchema)]
#[serde(tag = "element", rename_all = "lowercase")]
pub enum ElementItem {
    /// A fenced code block (doc).
    Codeblock {
        /// 1-based index in document order (fenced blocks only).
        index: usize,
        /// First token of the fence info string (as written; empty when
        /// the fence has no language).
        lang: String,
        /// Raw content between the fences (line endings included).
        content: String,
        /// 1-based document line of the opening fence.
        start_line: usize,
        /// 1-based document line of the closing fence (or the last
        /// content line for an unterminated block).
        end_line: usize,
        /// Byte offset of the opening fence's first character.
        start_offset: usize,
        /// Byte offset just past the closing fence — or the end of the
        /// document for an unterminated block.
        end_offset: usize,
        /// Whether the block has a closing fence; `false` =
        /// unterminated.
        closed: bool,
    },
    /// A top-level details block (doc).
    Details {
        /// 1-based index in document order (top-level blocks only).
        index: usize,
        /// The summary text (empty when the block has none).
        summary: String,
        /// Whether the block has a `<summary>` tag.
        has_summary: bool,
        /// Whether the summary's `</summary>` tag is present.
        summary_closed: bool,
        /// The content region (line-granular, `</summary>` line
        /// excluded).
        content: String,
        /// 1-based document line of `<details>`.
        start_line: usize,
        /// 1-based document line of `</details>` (or the last content
        /// line when unterminated).
        end_line: usize,
        /// Byte offset of the `<details>` tag.
        start_offset: usize,
        /// Byte offset just past the `</details>` line (or the end of
        /// the document when unterminated).
        end_offset: usize,
        /// `false` when the block is unterminated.
        closed: bool,
    },
    /// A markdown link of one section (doc).
    Link {
        /// 1-based index addressing the `link_edit` / `link_remove`
        /// element ops of the `edit` tool.
        index: usize,
        /// The link label, as written.
        label: String,
        /// The link destination, as written.
        uri: String,
    },
    /// A wikilink of one section (doc).
    Wikilink {
        /// 1-based index addressing the `wikilink_edit` /
        /// `wikilink_remove` element ops of the `edit` tool.
        index: usize,
        /// The link target, as written.
        target: String,
        /// The alias, when present.
        alias: Option<String>,
    },
    /// A `## Related` entry (doc or issue).
    Related {
        /// 1-based index in source order.
        index: usize,
        /// `link` (markdown link) or `wikilink`.
        kind: String,
        /// The link label / wikilink alias, when present.
        label: Option<String>,
        /// The link uri / wikilink target.
        target: String,
    },
    /// A checklist item of the `## Subtasks` section (issue).
    Subtask {
        /// 1-based position within the section (checkbox items only).
        index: usize,
        /// Whether the checkbox is checked.
        done: bool,
        /// The item text after the checkbox marker.
        text: String,
    },
}

/// The view-switched result of an [`elements`] call: one enum so the ONE
/// `elements` tool returns ONE typed surface. Internally tagged — every
/// payload carries its `"view"` discriminator on the wire, the
/// [`ReadViewResult`] convention.
#[derive(Debug, Clone, PartialEq, serde::Serialize, schemars::JsonSchema)]
#[serde(tag = "view", rename_all = "lowercase")]
pub enum ElementsResult {
    /// The target-scoped kind catalogue (no window, no items).
    Map(ElementsMapResult),
    /// The doc's fenced code blocks.
    Codeblock(ElementsListing),
    /// The doc's top-level `<details>` blocks.
    Details(ElementsListing),
    /// The links of one named section.
    Link(ElementsListing),
    /// The wikilinks of one named section.
    Wikilink(ElementsListing),
    /// The `## Related` entries (docs AND issues).
    Related(ElementsListing),
    /// The ## Subtasks checklist (issues only).
    Subtask(ElementsListing),
}

/// Result of the `map` view: the element kinds the resolved target
/// serves, each with its section scoping — generated from
/// [`ElementView::supports`], one source of truth.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct ElementsMapResult {
    /// The doc/issue id — the caller's reference for a register entry,
    /// whose register key is its identity.
    pub id: String,
    /// The resolved target kind (`ImportedDoc` | `LiveIssue` |
    /// `ArchivedIssue` — the `read` tool's convention).
    pub target: TargetKind,
    /// SHA-256 version token of the entity's current bytes — the
    /// read-side token belongs on every listing, so an agent can thread
    /// it into a subsequent mutating call without a second read.
    pub version: String,
    /// The supported element kinds, in catalogue order.
    pub supported: Vec<ElementSupport>,
}

/// One `map` catalogue entry: an element kind and whether it reads a
/// named section.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct ElementSupport {
    /// The element kind.
    pub view: ElementView,
    /// Whether the kind reads one named section (the link/wikilink
    /// pair).
    pub section_scoped: bool,
}

/// Result of one item view: the entity identity, the version token, the
/// applied `limit`/`offset` window beside the pre-window `total`, and
/// the listed items. The details-only `stray_closes` rides the envelope
/// (serialized only when non-empty) so a response never carries dead
/// fields.
#[derive(Debug, Clone, PartialEq, serde::Serialize, schemars::JsonSchema)]
pub struct ElementsListing {
    /// The doc/issue id — the caller's reference for a register entry,
    /// whose register key is its identity.
    pub id: String,
    /// The resolved target kind (`ImportedDoc` | `LiveIssue` |
    /// `ArchivedIssue` — the `read` tool's convention).
    pub target: TargetKind,
    /// SHA-256 version token of the entity's current bytes — the
    /// read-side token belongs on every listing, so an agent can thread
    /// it into a subsequent mutating call without a second read.
    pub version: String,
    /// The applied window: at most `limit` items after skipping
    /// `offset`.
    pub limit: usize,
    /// The number of leading items the window skipped.
    pub offset: usize,
    /// The item count before the window.
    pub total: usize,
    /// The listed elements, per kind.
    pub items: Vec<ElementItem>,
    /// `details` only: 1-based lines of stray `</details>` tags (no
    /// matching open).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stray_closes: Vec<usize>,
}

/// Errors from [`elements`]. Unsupported view×entity
/// combinations reject LOUDLY per request (the `edit` seam's
/// `supports()` convention): a typo must never silently empty-list.
#[derive(Debug, Error)]
pub enum ElementsError {
    /// The target reference could not be resolved.
    #[error(transparent)]
    Resolve(#[from] TargetError),
    /// Plain Markdown is not an element target (element views apply to
    /// nask docs and issues only).
    #[error("element lists apply to nask docs and issues; {0} is plain Markdown")]
    PlainMarkdown(String),
    /// A doc-side kind was requested at an issue target.
    #[error(
        "{element} lists apply to nask docs; issue bodies have no {element} element — \
         issue-side elements are related and subtask"
    )]
    DocOnlyElement {
        /// The requested view's wire tag.
        element: &'static str,
    },
    /// The issue-side subtask kind was requested at a doc target.
    #[error(
        "subtask lists apply to issues; doc bodies have no subtask element — \
         a doc has no managed ## Subtasks checklist"
    )]
    SubtaskOnDoc,
    /// A non-empty `section` was passed for a whole-entity view.
    #[error(
        "section scoping applies to the link and wikilink element lists; \
         {element} lists cover the whole entity — omit section"
    )]
    SectionUnsupported {
        /// The requested view's wire tag.
        element: &'static str,
    },
    /// The window's `limit` was zero (the shared paginate seam).
    #[error(transparent)]
    Paginate(#[from] PaginateError),
    /// The doc entity could not be read.
    #[error(transparent)]
    Doc(#[from] crate::doc::DocError),
    /// The issue entity could not be read.
    #[error(transparent)]
    Issue(#[from] crate::issue::IssueError),
    /// The link/wikilink section path matched nothing (the retired
    /// tools' loud `SectionNotFound` — an empty section path is the
    /// same error, never a silent whole-doc scan).
    #[error(transparent)]
    Parse(#[from] crate::parse::ParseError),
}

/// Serve one view of a doc/issue target's elements.
///
/// The entity comes from the resolved target: docs run the doc scanners,
/// issues (live or archived) run the issue scanners. Unsupported
/// view×entity combinations reject loudly ([`ElementsError`]); the
/// scanners are the existing per-view seams, so semantics are
/// field-for-field faithful.
///
/// `map` is the target-scoped kind catalogue, generated from
/// [`ElementView::supports`] — the same gate this seam applies. It is
/// windowless: a positive `limit`/`offset` has no effect on the
/// catalogue, while `limit: 0` rejects loudly on every view.
///
/// Section scoping exists only for the link/wikilink pair, which passes
/// `section` straight to [`crate::edit_ops::link_list`] /
/// [`crate::edit_ops::wikilink_list`] (an empty section path is their
/// loud `SectionNotFound`, preserved); every other view covers the
/// whole entity and rejects a non-empty section.
///
/// The `limit`/`offset` window rides the shared [`paginate`] seam
/// (`limit: 0` is the loud [`PaginateError::LimitZero`], validated for
/// every view before the view dispatch); the result echoes the applied
/// window beside the pre-window `total`.
///
/// # Errors
///
/// [`ElementsError::Resolve`] / [`ElementsError::PlainMarkdown`] /
/// [`ElementsError::DocOnlyElement`] / [`ElementsError::SubtaskOnDoc`] /
/// [`ElementsError::SectionUnsupported`] for target and combination
/// rejections; [`ElementsError::Paginate`] for `limit: 0`;
/// [`ElementsError::Doc`] / [`ElementsError::Issue`] /
/// [`ElementsError::Parse`] for entity reads and section scans.
pub fn elements(
    vault: &crate::vault::Vault,
    reference: &str,
    view: ElementView,
    section: &[&str],
    limit: usize,
    offset: usize,
) -> Result<ElementsResult, ElementsError> {
    let target = crate::target::resolve(vault, reference)?;
    let kind = target.kind();
    if kind == TargetKind::PlainMarkdown {
        return Err(ElementsError::PlainMarkdown(reference.to_string()));
    }
    if !view.supports(kind) {
        return Err(match view {
            ElementView::Subtask => ElementsError::SubtaskOnDoc,
            other => ElementsError::DocOnlyElement {
                element: other.wire_name(),
            },
        });
    }
    if view.whole_entity() && !section.is_empty() {
        return Err(ElementsError::SectionUnsupported {
            element: view.wire_name(),
        });
    }
    // The window is validated for every view: a zero `limit` is loud
    // misuse even on the windowless `map` catalogue, where a positive
    // window is a documented no-op (the catalogue is inherently bounded).
    if limit == 0 {
        return Err(ElementsError::Paginate(PaginateError::LimitZero));
    }
    match kind {
        TargetKind::ImportedDoc => {
            let doc = crate::doc::read_doc(vault, reference)?;
            // A register entry was authored by the repository: its register
            // entry is its identity, so the listing reports the caller's
            // reference rather than an id the file's stale block carries.
            let id = crate::doc::reported_id(vault, &doc).unwrap_or_else(|| reference.to_string());
            let version = doc.version();
            if view == ElementView::Map {
                return Ok(ElementsResult::Map(catalogue(id, kind, version)));
            }
            let listing = ElementsListing {
                id,
                target: kind,
                version,
                limit,
                offset,
                total: 0,
                items: Vec::new(),
                stray_closes: Vec::new(),
            };
            let listing = assemble_doc_listing(&doc, view, section, &doc.doc.body, listing)?;
            finish_window(view, listing)
        }
        TargetKind::LiveIssue | TargetKind::ArchivedIssue => {
            let id = target.identifier().unwrap_or(reference).to_string();
            let issue = crate::issue::read_issue(vault, reference)?;
            let version = issue.version();
            if view == ElementView::Map {
                return Ok(ElementsResult::Map(catalogue(id, kind, version)));
            }
            let listing = ElementsListing {
                id,
                target: kind,
                version,
                limit,
                offset,
                total: 0,
                items: Vec::new(),
                stray_closes: Vec::new(),
            };
            let listing = assemble_issue_listing(&issue, view, listing);
            finish_window(view, listing)
        }
        TargetKind::PlainMarkdown => unreachable!("rejected above"),
    }
}

/// The target-scoped kind catalogue: every element kind the target kind
/// serves, each with its section scoping — generated from
/// [`ElementView::supports`], never a duplicated support literal.
fn catalogue(id: String, target: TargetKind, version: String) -> ElementsMapResult {
    let supported = [
        ElementView::Codeblock,
        ElementView::Details,
        ElementView::Link,
        ElementView::Wikilink,
        ElementView::Related,
        ElementView::Subtask,
    ]
    .into_iter()
    .filter(|view| view.supports(target))
    .map(|view| ElementSupport {
        view,
        section_scoped: !view.whole_entity(),
    })
    .collect();
    ElementsMapResult {
        id,
        target,
        version,
        supported,
    }
}

/// Apply the window to an assembled listing: `total` reports the
/// pre-window count, the items are the `offset`-skipped `limit`-capped
/// page, and the view names the result arm.
fn finish_window(
    view: ElementView,
    mut listing: ElementsListing,
) -> Result<ElementsResult, ElementsError> {
    listing.total = listing.items.len();
    listing.items = paginate(
        std::mem::take(&mut listing.items),
        Some(listing.limit),
        listing.offset,
    )?;
    Ok(match view {
        ElementView::Codeblock => ElementsResult::Codeblock(listing),
        ElementView::Details => ElementsResult::Details(listing),
        ElementView::Link => ElementsResult::Link(listing),
        ElementView::Wikilink => ElementsResult::Wikilink(listing),
        ElementView::Related => ElementsResult::Related(listing),
        ElementView::Subtask => ElementsResult::Subtask(listing),
        ElementView::Map => unreachable!("the catalogue carries no window"),
    })
}

/// The op of a [comments] call: enumerate the thread, fetch one comment by id, append a comment, or replace an existing comment's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
#[expect(
    clippy::doc_markdown,
    reason = "model-facing schema text is plain prose with no markdown backticks"
)]
pub enum CommentOp {
    /// Enumerate the target's comment thread.
    List,
    /// Fetch one comment by id (a top-level comment with its reply subtree, or a reply on its own).
    Show,
    /// Append a comment (or, with reply_to, a reply nested under an existing top-level comment).
    Add,
    /// Replace an existing comment's body (id, author, and creation time preserved).
    Update,
}

impl CommentOp {
    /// The stable lowercase wire tag of this op.
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Show => "show",
            Self::Add => "add",
            Self::Update => "update",
        }
    }
}

/// One index entry of a comment listing: the comment's identity,
/// attribution, and its parent link — the body reads back through
/// [`CommentOp::Show`], so a listing stays bounded regardless of comment
/// length.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct CommentIndexEntry {
    /// Short id unique within the target (`c1`, `c2`; replies `c1-r1`).
    pub id: String,
    /// The resolved author identity.
    pub author: String,
    /// RFC3339 timestamp of the comment.
    pub at: String,
    /// The parent top-level comment id when this entry is a reply;
    /// absent for a top-level comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
}

/// The flat index projection of a parsed thread: one entry per comment in
/// thread order (each top-level entry followed by its replies), identity
/// and attribution only — never a body. The flat entry list matches the
/// managed marker's count convention (replies included), so list windows
/// and counts agree with the fold summary.
fn comment_index(comments: &[crate::comment::DocComment]) -> Vec<CommentIndexEntry> {
    comments
        .iter()
        .flat_map(|comment| {
            std::iter::once(CommentIndexEntry {
                id: comment.id.clone(),
                author: comment.author.clone(),
                at: comment.at.clone(),
                reply_to: None,
            })
            .chain(comment.replies.iter().map(|reply| CommentIndexEntry {
                id: reply.id.clone(),
                author: reply.author.clone(),
                at: reply.at.clone(),
                reply_to: Some(comment.id.clone()),
            }))
        })
        .collect()
}

/// Result of a [`comments`] call: the target identity, the op that ran,
/// the current version token, the index-only thread listing (windowed for
/// `list`), and — for the single-comment ops — the affected comment
/// verbatim.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema)]
pub struct CommentsResult {
    /// The target's id (frontmatter/issue id).
    pub id: String,
    /// The resolved target kind.
    pub target: TargetKind,
    /// The op that ran.
    pub op: CommentOp,
    /// The version token of the state after the call (the token a
    /// subsequent mutation binds with).
    pub version: String,
    /// The thread's index in document order — one entry per comment
    /// (top-level comments and their replies, replies carrying
    /// `reply_to`), identity and attribution only (the body reads back
    /// through `show`). Windowed for `list`, the `show` selection's
    /// entries (with its replies) for `show`, the refreshed thread index
    /// for the mutating ops.
    pub comments: Vec<CommentIndexEntry>,
    /// The listing window's cap (`list` only): at most `limit` entries
    /// after skipping `offset`; omitted when the call ran uncapped. The
    /// other ops apply no window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    /// The number of leading entries the window skipped (`list` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    /// The thread's entry count before the window (`list` only; replies
    /// included, the managed marker's convention).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    /// The selected (`show`) or affected (`add` / `update`) comment,
    /// verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<crate::comment::DocComment>,
    /// Whether a mutating op changed the target.
    pub changed: bool,
}

/// Errors from a [`comments`] call.
#[derive(Debug, Error)]
pub enum CommentsError {
    /// The target reference could not be resolved.
    #[error(transparent)]
    Resolve(#[from] TargetError),
    /// The target's bytes could not be read (the empty thread a register
    /// entry serves still carries the file's current version token).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Plain Markdown carries no comment thread (comments apply to
    /// nask docs and issues only).
    #[error("comments apply to nask docs and issues; {0} is plain Markdown")]
    PlainMarkdown(String),
    /// The doc entity could not be read.
    #[error(transparent)]
    Doc(#[from] crate::doc::DocError),
    /// The issue entity could not be read.
    #[error(transparent)]
    Issue(#[from] crate::issue::IssueError),
    /// The `## Comments` section is present but malformed.
    #[error(transparent)]
    Comment(#[from] crate::comment::CommentError),
    /// The selected comment id named no comment in the thread.
    #[error("comment id {id} not found on {target} — the thread has {count} comment(s): {known}")]
    CommentNotFound {
        /// The caller-facing target reference.
        target: String,
        /// The selected comment id.
        id: String,
        /// The thread's comment count (top-level entries plus replies).
        count: usize,
        /// The known comment ids, in thread order (comma-separated).
        known: String,
    },
    /// The mutating op's versioned write failed.
    #[error(transparent)]
    Edit(#[from] UnifiedEditError),
    /// The listing window's `limit` was zero (the shared paginate seam,
    /// validated on every op).
    #[error(transparent)]
    Paginate(#[from] PaginateError),
    /// A required argument for the chosen op is missing.
    #[error("comments op {op}: {message}")]
    Missing {
        /// The op that was named.
        op: &'static str,
        /// What is missing and what to pass.
        message: String,
    },
}

/// The ONE comments surface for docs and issues: enumerate the thread,
/// fetch one comment by id, append a comment, or replace an existing
/// comment's body. Enumeration serves an index-only listing through the
/// shared [`paginate`] window (identity and attribution per entry,
/// replies nested, bodies NOT carried — a body reads back through
/// `show`); the mutating ops route through the shared element-op seam
/// (the same versioned write, author chain, and entity routing the `edit`
/// tool uses).
///
/// `show` selects one comment by its id: a top-level comment with its
/// reply subtree, or a reply by its own id (replies nest one level
/// deep, so a selected reply carries none). The selector addresses the
/// parsed comment list — ids are stable across the stored comment
/// format. An unknown id is a loud
/// [`CommentsError::CommentNotFound`] naming the target, the id, and
/// the thread's comment count.
///
/// # Errors
///
/// [`CommentsError::Resolve`] / [`CommentsError::PlainMarkdown`] for
/// target rejection; [`CommentsError::Io`] when a register entry's bytes
/// cannot be read for its version token; [`CommentsError::CommentNotFound`]
/// for an unknown selected id; [`CommentsError::Doc`] / [`CommentsError::Issue`] /
/// [`CommentsError::Comment`] for entity reads and thread parses;
/// [`CommentsError::Edit`] for a rejected or stale mutation;
/// [`CommentsError::Paginate`] for `limit: 0`;
/// [`CommentsError::Missing`] when `add`/`update` lack their required
/// arguments.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "one flat seam mirrors the op payload both transports forward — its dispatch is \
              four short arms over a shared preamble; splitting would duplicate the arms"
)]
pub fn comments(
    vault: &crate::vault::Vault,
    reference: &str,
    op: CommentOp,
    comment_id: Option<&str>,
    body: Option<&str>,
    reply_to: Option<&str>,
    expect_version: Option<&str>,
    limit: Option<usize>,
    offset: usize,
) -> Result<CommentsResult, CommentsError> {
    // The window is validated for every op: a zero `limit` is loud misuse
    // even on the single-comment ops, which carry no window (the
    // `elements` convention).
    if limit.is_some_and(|limit| limit == 0) {
        return Err(CommentsError::Paginate(PaginateError::LimitZero));
    }
    match op {
        CommentOp::List => {
            let thread = read_comment_thread(vault, reference)?;
            // The window counts every entry (top-level comments and
            // replies) — the managed marker's count convention.
            let entries = comment_index(&thread.comments);
            let total = entries.len();
            let windowed = paginate(entries, limit, offset)?;
            Ok(CommentsResult {
                id: thread.id,
                target: thread.target,
                op,
                version: thread.version,
                comments: windowed,
                limit,
                offset: Some(offset),
                total: Some(total),
                comment: None,
                changed: false,
            })
        }
        CommentOp::Show => {
            let Some(comment_id) = comment_id else {
                return Err(CommentsError::Missing {
                    op: op.wire_name(),
                    message: "pass comment_id naming the comment to fetch".to_string(),
                });
            };
            let thread = read_comment_thread(vault, reference)?;
            let selected = select_comment(&thread.comments, comment_id, reference)?;
            let comment = selected.first().cloned();
            Ok(CommentsResult {
                id: thread.id,
                target: thread.target,
                op,
                version: thread.version,
                comments: comment_index(&selected),
                limit: None,
                offset: None,
                total: None,
                comment,
                changed: false,
            })
        }
        CommentOp::Add => {
            let Some(body) = body else {
                return Err(CommentsError::Missing {
                    op: op.wire_name(),
                    message: "pass body with the comment text".to_string(),
                });
            };
            let before = comment_ids(&read_comment_thread(vault, reference)?.comments);
            let op_arg = ElementOp::CommentAdd(crate::element_ops::CommentAddOp {
                body: body.to_string(),
                reply_to: reply_to.map(str::to_string),
            });
            let outcome = edit_elements(
                vault,
                reference,
                expect_version.unwrap_or(""),
                std::slice::from_ref(&op_arg),
                false,
                false,
            )?;
            let thread = read_comment_thread(vault, reference)?;
            let comment = find_by_id(&thread.comments, |id| !before.iter().any(|b| b == id));
            Ok(CommentsResult {
                id: thread.id,
                target: thread.target,
                op,
                version: outcome.result.version,
                comments: comment_index(&thread.comments),
                limit: None,
                offset: None,
                total: None,
                comment,
                changed: outcome.result.changed,
            })
        }
        CommentOp::Update => {
            let Some(comment_id) = comment_id else {
                return Err(CommentsError::Missing {
                    op: op.wire_name(),
                    message: "pass comment_id naming the comment to update".to_string(),
                });
            };
            let Some(body) = body else {
                return Err(CommentsError::Missing {
                    op: op.wire_name(),
                    message: "pass body with the replacement text".to_string(),
                });
            };
            let op_arg = ElementOp::CommentUpdate(crate::element_ops::CommentUpdateOp {
                comment_id: comment_id.to_string(),
                body: body.to_string(),
            });
            let outcome = edit_elements(
                vault,
                reference,
                expect_version.unwrap_or(""),
                std::slice::from_ref(&op_arg),
                false,
                false,
            )?;
            let thread = read_comment_thread(vault, reference)?;
            let comment = find_by_id(&thread.comments, |id| id == comment_id);
            Ok(CommentsResult {
                id: thread.id,
                target: thread.target,
                op,
                version: outcome.result.version,
                comments: comment_index(&thread.comments),
                limit: None,
                offset: None,
                total: None,
                comment,
                changed: outcome.result.changed,
            })
        }
    }
}

/// One resolved comment thread: the target identity, its kind, the
/// current version token, and the parsed comment tree — before any index
/// projection or window.
struct CommentThread {
    id: String,
    target: TargetKind,
    version: String,
    comments: Vec<crate::comment::DocComment>,
}

/// Read the resolved target's comment thread.
///
/// One disk read per call: docs scan their body's managed `## Comments`
/// section, issues (live or archived) carry the materialized thread. A
/// register entry reports an empty thread from one byte read: it owns no
/// managed `## Comments`, so its authored heading is never parsed as one.
fn read_comment_thread(
    vault: &crate::vault::Vault,
    reference: &str,
) -> Result<CommentThread, CommentsError> {
    let target = crate::target::resolve(vault, reference)?;
    let kind = target.kind();
    // A register entry was authored by the repository: it owns no managed
    // `## Comments` section, so the read ops report an empty thread and the
    // file's authored heading is never parsed as one. The version token
    // still comes from the current bytes, so a caller's follow-up write
    // carries the token this read served.
    if target.protection_context(vault).is_registered() {
        let text = std::fs::read_to_string(target.path())?;
        return Ok(CommentThread {
            id: reference.to_string(),
            target: kind,
            version: crate::edit_batch::version_for(&text),
            comments: Vec::new(),
        });
    }
    if kind == TargetKind::PlainMarkdown {
        return Err(CommentsError::PlainMarkdown(reference.to_string()));
    }
    let (id, version, comments) = match kind {
        TargetKind::ImportedDoc => {
            let doc = crate::doc::read_doc(vault, reference)?;
            let id = doc.field_str("id").unwrap_or_else(|| reference.to_string());
            let version = doc.version();
            let comments = crate::comment::comments(&doc.doc.body)?;
            (id, version, comments)
        }
        TargetKind::LiveIssue | TargetKind::ArchivedIssue => {
            let id = target.identifier().unwrap_or(reference).to_string();
            let issue = crate::issue::read_issue(vault, reference)?;
            (id, issue.version(), issue.comments)
        }
        TargetKind::PlainMarkdown => unreachable!("rejected above"),
    };
    Ok(CommentThread {
        id,
        target: kind,
        version,
        comments,
    })
}

/// Every comment id in a thread, top-level entries and replies.
fn comment_ids(comments: &[crate::comment::DocComment]) -> Vec<String> {
    let mut ids = Vec::new();
    for comment in comments {
        ids.push(comment.id.clone());
        for reply in &comment.replies {
            ids.push(reply.id.clone());
        }
    }
    ids
}

/// The comment (top-level or reply) whose id satisfies `matches`.
fn find_by_id(
    comments: &[crate::comment::DocComment],
    matches: impl Fn(&str) -> bool,
) -> Option<crate::comment::DocComment> {
    for comment in comments {
        if matches(&comment.id) {
            return Some(comment.clone());
        }
        if let Some(reply) = comment.replies.iter().find(|reply| matches(&reply.id)) {
            return Some(reply.clone());
        }
    }
    None
}

/// Apply the `show` selection to a parsed thread: the matching
/// top-level comment (with its reply subtree) or reply is kept as the
/// single entry; an unknown id rejects loudly with the target, the id,
/// and the thread's comment count (top-level entries plus replies), so
/// the caller can correct the id without a second read.
fn select_comment(
    comments: &[crate::comment::DocComment],
    comment_id: &str,
    reference: &str,
) -> Result<Vec<crate::comment::DocComment>, CommentsError> {
    if let Some(comment) = comments.iter().find(|comment| comment.id == comment_id) {
        return Ok(vec![comment.clone()]);
    }
    if let Some(reply) = comments
        .iter()
        .find_map(|comment| comment.replies.iter().find(|reply| reply.id == comment_id))
    {
        return Ok(vec![reply.clone()]);
    }
    let known: Vec<&str> = comments
        .iter()
        .flat_map(|comment| {
            std::iter::once(comment.id.as_str())
                .chain(comment.replies.iter().map(|reply| reply.id.as_str()))
        })
        .collect();
    Err(CommentsError::CommentNotFound {
        target: reference.to_string(),
        id: comment_id.to_string(),
        count: known.len(),
        known: known.join(", "),
    })
}

/// Run the doc-side scanner for the element and assemble the envelope
/// (the entity is already read: one disk read per listing).
///
/// Scan frames: the codeblock/details arms scan
/// [`crate::doc::Doc::doc`] `to_markdown()` — the FULL document text —
/// matching the retired `doc_codeblock_list`/`doc_details_list` handlers,
/// the unchanged CLI porcelain, and the `edit` seam's coordinate space
/// (file-relative line/offset values). The link/wikilink/related arms
/// scan `body` — also the retired handlers' text — so their values are
/// body-relative, as they always were.
fn assemble_doc_listing(
    doc: &crate::doc::Doc,
    view: ElementView,
    section: &[&str],
    body: &str,
    mut listing: ElementsListing,
) -> Result<ElementsListing, ElementsError> {
    match view {
        ElementView::Codeblock => {
            listing.items = crate::codeblock::codeblocks(&doc.doc.to_markdown())
                .into_iter()
                .map(|block| ElementItem::Codeblock {
                    index: block.index,
                    lang: block.lang,
                    content: block.content,
                    start_line: block.start_line,
                    end_line: block.end_line,
                    start_offset: block.start,
                    end_offset: block.end,
                    closed: block.closed,
                })
                .collect();
        }
        ElementView::Details => {
            let scan = crate::details::details_blocks(&doc.doc.to_markdown());
            listing.stray_closes = scan.stray_closes;
            listing.items = scan
                .blocks
                .into_iter()
                .map(|block| ElementItem::Details {
                    index: block.index,
                    summary: block.summary,
                    has_summary: block.has_summary,
                    summary_closed: block.summary_closed,
                    content: block.content,
                    start_line: block.start_line,
                    end_line: block.end_line,
                    start_offset: block.start,
                    end_offset: block.end,
                    closed: block.closed,
                })
                .collect();
        }
        ElementView::Link => {
            listing.items = crate::edit_ops::link_list(body, section)?
                .into_iter()
                .map(|link| ElementItem::Link {
                    index: link.index,
                    label: link.label,
                    uri: link.uri,
                })
                .collect();
        }
        ElementView::Wikilink => {
            listing.items = crate::edit_ops::wikilink_list(body, section)?
                .into_iter()
                .map(|link| ElementItem::Wikilink {
                    index: link.index,
                    target: link.target,
                    alias: link.alias,
                })
                .collect();
        }
        ElementView::Related => {
            listing.items = crate::edit_ops::related_list(body)
                .into_iter()
                .map(|entry| ElementItem::Related {
                    index: entry.index,
                    kind: match entry.kind {
                        crate::edit_ops::RelatedEntryKind::Link => "link".to_string(),
                        crate::edit_ops::RelatedEntryKind::Wikilink => "wikilink".to_string(),
                    },
                    label: entry.label,
                    target: entry.target,
                })
                .collect();
        }
        ElementView::Map | ElementView::Subtask => {
            unreachable!("rejected by supports() for docs")
        }
    }
    Ok(listing)
}

/// Run the issue-side scanner for the view and fill the listing (live
/// and archived issues share one path — `issue::read_issue` already
/// materialized the record; issue-side views are all whole-entity, the
/// section gate rejects them before this runs).
fn assemble_issue_listing(
    issue: &crate::issue::Issue,
    view: ElementView,
    mut listing: ElementsListing,
) -> ElementsListing {
    match view {
        ElementView::Subtask => {
            listing.items = crate::subtask::subtasks(&issue.body)
                .unwrap_or_default()
                .into_iter()
                .map(|item| ElementItem::Subtask {
                    index: item.index,
                    done: item.done,
                    text: item.text,
                })
                .collect();
        }
        ElementView::Related => {
            listing.items = crate::edit_ops::related_list(&issue.body)
                .into_iter()
                .map(|entry| ElementItem::Related {
                    index: entry.index,
                    kind: match entry.kind {
                        crate::edit_ops::RelatedEntryKind::Link => "link".to_string(),
                        crate::edit_ops::RelatedEntryKind::Wikilink => "wikilink".to_string(),
                    },
                    label: entry.label,
                    target: entry.target,
                })
                .collect();
        }
        ElementView::Map
        | ElementView::Codeblock
        | ElementView::Details
        | ElementView::Link
        | ElementView::Wikilink => unreachable!("rejected by supports() for issues"),
    }
    listing
}

// ---------------------------------------------------------------------------
// Tests — element-op seam
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests unwrap freely
mod element_seam_tests {
    use crate::element_ops::{
        ElementOp, FrontmatterRemoveOp, FrontmatterSetJsonOp, FrontmatterSetOp,
    };
    use crate::unified::{UnifiedEditError, edit_elements};
    use crate::vault::Vault;

    /// Scratch vault with one seeded doc. The `author:` config is pinned so
    /// the element-seam fixtures never resolve an identity through the
    /// host's git config.
    fn seeded_vault(name: &str) -> Vault {
        let dir = crate::test_support::scratch_path(format!(
            "nask-element-seam-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let vault = Vault::init(&dir, "TEST").expect("vault init");
        crate::test_support::set_vault_author(&dir, "element-seam")
            .expect("pin the scratch vault author");
        let created =
            crate::doc::create_doc_with_fields(&vault, "doc", "Seam target", None, None, &[])
                .expect("seed doc");
        assert!(created.path.exists());
        vault
    }

    fn seeded_path(vault: &Vault) -> std::path::PathBuf {
        crate::doc::read_doc(vault, "seam-target")
            .expect("seed doc path")
            .path
    }

    fn read_version(vault: &Vault) -> String {
        let doc = crate::doc::read_doc(vault, "seam-target").expect("read seed doc");
        doc.version()
    }

    #[test]
    fn stale_version_rejects_with_expected_current_tokens_per_op() {
        let vault = seeded_vault("stale-verdicts");
        let ops = vec![
            ElementOp::FrontmatterSet(FrontmatterSetOp {
                field: "a".into(),
                value: "1".into(),
                string: None,
            }),
            ElementOp::FrontmatterRemove(FrontmatterRemoveOp { field: "b".into() }),
        ];
        let error =
            edit_elements(&vault, "seam-target", "stale-token", &ops, false, false).unwrap_err();
        match error {
            UnifiedEditError::Rejected(rejection) => {
                assert!(!rejection.applied);
                assert_eq!(rejection.ops.len(), 2, "one verdict per input op");
                for verdict in &rejection.ops {
                    assert!(!verdict.ok);
                    let reason = verdict.reason.as_deref().unwrap_or_default();
                    assert!(
                        reason.contains("you sent stale-token") && reason.contains("current is"),
                        "stale reason carries BOTH tokens: {reason}"
                    );
                }
            }
            other => panic!("expected a structured rejection: {other:?}"),
        }
        // Nothing written.
        let fresh = read_version(&vault);
        let _ = std::fs::remove_dir_all(&vault.root);
        assert_ne!(fresh, "");
    }

    #[test]
    fn set_and_remove_chain_in_one_batch() {
        let vault = seeded_vault("chain");
        let version = read_version(&vault);
        let ops = vec![
            ElementOp::FrontmatterSet(FrontmatterSetOp {
                field: "tag".into(),
                value: "[x]".into(),
                string: None,
            }),
            ElementOp::FrontmatterRemove(FrontmatterRemoveOp {
                field: "gone".into(),
            }),
        ];
        let outcome = edit_elements(&vault, "seam-target", &version, &ops, false, false)
            .map_err(|error| format!("{error}"))
            .expect("element batch applies");
        assert!(outcome.result.changed);
        assert_eq!(outcome.result.elements.len(), 2);
        assert_eq!(outcome.result.elements[0].op, "frontmatter_set");
        assert_eq!(outcome.result.operation_count, 2);
        // Post-write version differs from the caller's token.
        assert_ne!(outcome.result.version, version);
        // On-disk frontmatter holds the merged state.
        let on_disk = std::fs::read_to_string(outcome.path).unwrap();
        assert!(on_disk.contains("tag:"), "{on_disk}");
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn non_doc_target_rejects_every_op_with_guidance() {
        let vault = seeded_vault("kind-gate");
        // A plain markdown file under docs/ that is NOT an imported doc.
        let plain = vault.docs_dir().join("plain-notes.md");
        std::fs::write(&plain, "---\ntitle: plain\n---\n\nbody\n").expect("write plain file");
        let ops = vec![ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "f".into(),
            value: "v".into(),
            string: None,
        })];
        let error =
            edit_elements(&vault, "docs/plain-notes.md", "unused", &ops, false, false).unwrap_err();
        match error {
            UnifiedEditError::Rejected(rejection) => {
                let verdict = &rejection.ops[0];
                let suggestion = verdict.suggestion.as_deref().unwrap_or_default();
                assert!(
                    suggestion.contains("docs/"),
                    "guidance points back at doc references: {suggestion}"
                );
            }
            other => panic!("expected rejection: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn category_set_rejects_company_of_other_ops() {
        let vault = seeded_vault("alone");
        let version = read_version(&vault);
        let ops = vec![
            ElementOp::CategorySet(crate::element_ops::CategorySetOp {
                category: "deep".into(),
            }),
            ElementOp::FrontmatterSet(FrontmatterSetOp {
                field: "k".into(),
                value: "v".into(),
                string: None,
            }),
        ];
        let error = edit_elements(&vault, "seam-target", &version, &ops, false, false).unwrap_err();
        match error {
            UnifiedEditError::Rejected(rejection) => {
                let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
                assert!(
                    reason.contains("alone") || reason.contains("run alone"),
                    "{reason}"
                );
            }
            other => panic!("expected rejection: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn dry_run_reports_without_writing() {
        let vault = seeded_vault("dry-run");
        let version = read_version(&vault);
        let before = std::fs::read_to_string(seeded_path(&vault)).unwrap();
        let ops = vec![ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "planned".into(),
            value: "yes".into(),
            string: None,
        })];
        let outcome =
            edit_elements(&vault, "seam-target", &version, &ops, true, false).expect("dry run ok");
        assert!(outcome.result.dry_run);
        assert!(
            outcome.result.changed,
            "dry run still reports the planned change"
        );
        // Nothing was written, so no new token was minted: the reported
        // version must EQUAL the pre-write read version (an earlier
        // assert_ne! compared a hash token against whole-file
        // text and could never fail).
        assert_eq!(
            outcome.result.version, version,
            "dry run mints no new version token"
        );
        let after = std::fs::read_to_string(seeded_path(&vault)).unwrap();
        assert_eq!(
            before, after,
            "the file must be byte-identical after a dry run"
        );
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn set_json_merge_and_reserved_key_roundtrip() {
        let vault = seeded_vault("merge");
        let version = read_version(&vault);
        let good = ElementOp::FrontmatterSetJson(FrontmatterSetJsonOp {
            json: r#"{"owner": "alice"}"#.into(),
        });
        let bad = ElementOp::FrontmatterSetJson(FrontmatterSetJsonOp {
            json: r#"{"title": "tool-managed!"}"#.into(),
        });
        let error = edit_elements(
            &vault,
            "seam-target",
            &version,
            &[good.clone(), bad],
            false,
            false,
        )
        .expect_err("reserved key must reject");
        assert!(matches!(error, UnifiedEditError::Rejected(_)));
        // The valid op alone succeeds.
        let outcome =
            edit_elements(&vault, "seam-target", &version, &[good], false, false).unwrap();
        assert_eq!(outcome.result.elements[0].keys, vec!["owner"]);
        let _ = std::fs::remove_dir_all(&vault.root);
    }
    // -----------------------------------------------------------------
    // The relationships family seam (docs AND issues)
    // -----------------------------------------------------------------

    use crate::element_ops::{CommentAddOp, RelatedAddOp, RelatedRemoveOp, SupersedesAddOp};

    /// Seed one issue into the vault (`create_issue` with the default type).
    fn seed_issue(vault: &Vault, title: &str) -> String {
        let issue =
            crate::issue::create_issue(vault, title, Some("seed body\n")).expect("seed issue");
        issue.id
    }

    fn issue_version(vault: &Vault, id: &str) -> String {
        crate::issue::read_issue(vault, id)
            .expect("read issue")
            .version()
    }

    #[test]
    fn f4_link_target_context_resolves_once_per_batch_not_per_op() {
        let vault = seeded_vault("f4-once");
        let version = read_version(&vault);
        let scan_before = crate::graph::scan_probe::count();
        // A multi-op link-family batch: every op consumes the context.
        let ops: Vec<ElementOp> = (0..5)
            .map(|i| {
                ElementOp::LinkAdd(crate::element_ops::LinkAddOp {
                    label: format!("l{i}"),
                    uri: format!("https://example.com/{i}"),
                    related: None,
                    path: vec!["Seam target".to_string()],
                })
            })
            .collect();
        let outcome = edit_elements(&vault, "seam-target", &version, &ops, false, false)
            .expect("batch applies");
        assert!(outcome.result.changed);
        let scan_after = crate::graph::scan_probe::count();
        assert_eq!(
            scan_after - scan_before,
            1,
            "the vault-wide scan runs EXACTLY ONCE per batch (F4 hoist), not per op"
        );
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn f4_pure_text_batches_skip_the_vault_scan_entirely() {
        let vault = seeded_vault("f4-skip");
        let version = read_version(&vault);
        let scan_before = crate::graph::scan_probe::count();
        let ops = vec![ElementOp::FrontmatterSet(FrontmatterSetOp {
            field: "a".into(),
            value: "1".into(),
            string: None,
        })];
        edit_elements(&vault, "seam-target", &version, &ops, false, false).expect("applies");
        let scan_after = crate::graph::scan_probe::count();
        assert_eq!(
            scan_after - scan_before,
            0,
            "no op consumes the context: no scan at all (no regression for text batches)"
        );
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn related_add_persists_entry_on_doc_and_returns_report() {
        let vault = seeded_vault("rel-doc");
        let version = read_version(&vault);
        let ops = vec![ElementOp::RelatedAdd(RelatedAddOp {
            issue: None,
            doc: None,
            uri: Some("https://example.com/spec".into()),
            label: Some("spec".into()),
        })];
        let outcome = edit_elements(&vault, "seam-target", &version, &ops, false, false).unwrap();
        assert!(outcome.result.changed);
        assert_eq!(
            outcome.result.elements[0].details,
            vec!["added uri entry: - [spec](https://example.com/spec)"]
        );
        let on_disk = std::fs::read_to_string(seeded_path(&vault)).unwrap();
        assert!(
            on_disk.contains("- [spec](https://example.com/spec)"),
            "entry persisted: {on_disk}"
        );
        assert_ne!(
            outcome.result.version, version,
            "read-back token is post-write"
        );
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn supersedes_add_runs_alone_through_the_links_seam_on_docs() {
        let vault = seeded_vault("sup-doc");
        let other = crate::doc::create_doc_with_fields(&vault, "doc", "Older", None, None, &[])
            .expect("second doc");
        let other_stem = other
            .path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("stem")
            .to_string();
        let version = read_version(&vault);
        // Composed with anything -> rejected upfront, nothing written.
        let mixed = vec![
            ElementOp::SupersedesAdd(SupersedesAddOp {
                target: other_stem.clone(),
            }),
            ElementOp::FrontmatterSet(FrontmatterSetOp {
                field: "a".into(),
                value: "1".into(),
                string: None,
            }),
        ];
        let error =
            edit_elements(&vault, "seam-target", &version, &mixed, false, false).unwrap_err();
        assert!(matches!(error, UnifiedEditError::Rejected(_)));
        // Alone: the links seam writes both entities (checked path).
        let ops = vec![ElementOp::SupersedesAdd(SupersedesAddOp {
            target: other_stem,
        })];
        let outcome = edit_elements(&vault, "seam-target", &version, &ops, false, false).unwrap();
        assert!(outcome.result.changed);
        assert!(
            outcome.result.elements[0].details[0].starts_with("added supersedes edge"),
            "{:?}",
            outcome.result.elements[0].details
        );
        let on_disk = std::fs::read_to_string(seeded_path(&vault)).unwrap();
        assert!(
            on_disk.contains("supersedes:"),
            "source frontmatter written: {on_disk}"
        );
        let _ = other_stem;
        assert!(other.path.exists(), "the inverse target still exists");
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn related_and_comment_ops_apply_to_issues_with_history() {
        let vault = seeded_vault("rel-issue");
        let other_doc =
            crate::doc::create_doc_with_fields(&vault, "doc", "Linked", None, None, &[])
                .expect("doc");
        let target_id = seed_issue(&vault, "Related issue");
        let version = issue_version(&vault, &target_id);
        let ops = vec![
            ElementOp::RelatedAdd(RelatedAddOp {
                issue: None,
                doc: Some("docs/knowledge/linked.md".into()),
                uri: None,
                label: Some("linked doc".into()),
            }),
            ElementOp::CommentAdd(CommentAddOp {
                body: "threaded note".into(),
                reply_to: None,
            }),
        ];
        let outcome = edit_elements(&vault, &target_id, &version, &ops, false, false).unwrap();
        assert!(outcome.result.changed);
        assert_eq!(
            outcome.result.target,
            crate::target::TargetKind::LiveIssue,
            "the issue pipeline answers issue targets"
        );
        let issue = crate::issue::read_issue(&vault, &target_id).unwrap();
        assert!(
            issue
                .body
                .contains("[linked doc](../../docs/knowledge/linked.md)"),
            "related entry persisted in the issue body in the emitted \
             source-relative form"
        );
        assert_eq!(
            issue.comments.len(),
            1,
            "comment threaded through the struct"
        );
        assert!(
            issue
                .history
                .iter()
                .any(|entry| entry.contains("related: doc")),
            "issue history entry recorded: {:?}",
            issue.history
        );
        assert!(
            issue
                .history
                .iter()
                .any(|entry| entry.contains("comment added: c1")),
            "comment history entry recorded"
        );
        assert!(
            outcome.result.elements[1].details[0].starts_with(&format!("{target_id} comment c1")),
            "porcelain phrase carries the entity id: {:?}",
            outcome.result.elements[1].details
        );
        let _ = std::fs::remove_dir_all(&vault.root);
        let _ = other_doc;
    }

    #[test]
    fn doc_only_ops_reject_per_op_on_issue_targets() {
        let vault = seeded_vault("doc-only-issue");
        let target_id = seed_issue(&vault, "Doc-only target");
        let version = issue_version(&vault, &target_id);
        let ops = vec![
            ElementOp::FrontmatterSet(FrontmatterSetOp {
                field: "a".into(),
                value: "1".into(),
                string: None,
            }),
            ElementOp::RelatedRemove(RelatedRemoveOp {
                issue: None,
                doc: None,
                uri: Some("https://example.com/x".into()),
            }),
        ];
        let error = edit_elements(&vault, &target_id, &version, &ops, false, false).unwrap_err();
        match error {
            UnifiedEditError::Rejected(rejection) => {
                assert_eq!(rejection.ops.len(), 2, "one verdict per input op");
                assert!(!rejection.ops[0].ok, "doc-only op rejected on an issue");
                assert!(
                    rejection.ops[0]
                        .reason
                        .as_deref()
                        .unwrap_or_default()
                        .contains("frontmatter_set"),
                    "the verdict names the op tag: {:?}",
                    rejection.ops[0].reason
                );
                assert!(
                    rejection.ops[1].ok,
                    "the relationships op is accepted on issues"
                );
            }
            other => panic!("expected a structured rejection: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn issue_related_self_link_rejected_via_the_issue_id_check() {
        let vault = seeded_vault("rel-self");
        let target_id = seed_issue(&vault, "Self rel");
        let version = issue_version(&vault, &target_id);
        let ops = vec![ElementOp::RelatedAdd(RelatedAddOp {
            issue: Some(target_id.clone()),
            doc: None,
            uri: None,
            label: None,
        })];
        let error = edit_elements(&vault, &target_id, &version, &ops, false, false).unwrap_err();
        match error {
            UnifiedEditError::Rejected(rejection) => {
                assert!(
                    rejection.ops[0]
                        .reason
                        .as_deref()
                        .unwrap_or_default()
                        .contains("self-link"),
                    "id-based self check fires: {:?}",
                    rejection.ops[0].reason
                );
            }
            other => panic!("expected a structured rejection: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn issue_supersedes_delegates_and_reports_the_lists() {
        let vault = seeded_vault("sup-issue");
        let second = seed_issue(&vault, "Superseded issue");
        let target_id = seed_issue(&vault, "Superseding issue");
        let version = issue_version(&vault, &target_id);
        let ops = vec![ElementOp::SupersedesAdd(SupersedesAddOp {
            target: second.clone(),
        })];
        let outcome = edit_elements(&vault, &target_id, &version, &ops, false, false).unwrap();
        assert!(outcome.result.changed);
        assert_eq!(
            outcome.result.elements[0].details[0],
            format!("added supersedes edge {target_id} -> {second}")
        );
        let issue = crate::issue::read_issue(&vault, &target_id).unwrap();
        assert_eq!(issue.supersedes, vec![second.clone()]);
        assert!(
            issue
                .history
                .iter()
                .any(|entry| entry.contains(&format!("supersedes: {second}"))),
            "links-seam history entry recorded"
        );
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn issue_stale_version_rejects_with_token_verdicts() {
        let vault = seeded_vault("issue-stale");
        let target_id = seed_issue(&vault, "Stale issue");
        let ops = vec![ElementOp::CommentAdd(CommentAddOp {
            body: "late note".into(),
            reply_to: None,
        })];
        let error =
            edit_elements(&vault, &target_id, "stale-token", &ops, false, false).unwrap_err();
        match error {
            UnifiedEditError::Rejected(rejection) => {
                let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
                assert!(
                    reason.contains("you sent stale-token") && reason.contains("current is"),
                    "both tokens carried: {reason}"
                );
            }
            other => panic!("expected a structured rejection: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    /// The raw-bytes token the unified numbered read emits
    /// (`nask read` / `issue read`) is accepted by the element-edit gate
    /// on an ISSUE target even when the file's bytes differ from its
    /// canonical render (e.g. written before the quote-all policy). The
    /// live repro: a `comment_add` through this seam with the raw token
    /// was rejected "stale" while `sha256sum` proved the token matched
    /// the file. The write canonicalizes the file.
    #[test]
    fn issue_element_edit_accepts_the_raw_bytes_token_of_an_un_canonical_file() {
        let vault = seeded_vault("issue-raw-token");
        let target_id = seed_issue(&vault, "Raw token issue");
        let path = crate::issue::find_issue_path(&vault, &target_id).unwrap();
        let canonical = std::fs::read_to_string(&path).unwrap();
        // Hand-edit to a byte form that parses to the same issue but
        // differs from the canonical render (a pre-policy plain scalar).
        let raw = canonical.replace("type: \"task\"", "type: task");
        assert_ne!(raw, canonical, "the hand edit must change the bytes");
        std::fs::write(&path, &raw).unwrap();
        let raw_token = crate::edit_batch::version_for(&raw);
        let parsed = crate::issue::read_issue(&vault, &target_id).unwrap();
        assert_ne!(
            raw_token,
            parsed.version(),
            "raw and canonical tokens must differ for the hand-edited file"
        );

        let ops = vec![ElementOp::CommentAdd(CommentAddOp {
            body: "raw-token note".into(),
            reply_to: None,
        })];
        let outcome = edit_elements(&vault, &target_id, &raw_token, &ops, false, false)
            .expect("the raw-bytes token of an un-canonicalized issue must be accepted");
        assert!(outcome.result.changed);
        // The write canonicalizes: persisted bytes equal the canonical render.
        let on_disk = std::fs::read_to_string(&path).unwrap();
        let reparsed = crate::issue::read_issue(&vault, &target_id).unwrap();
        assert_eq!(
            on_disk,
            crate::issue::render_issue(&reparsed),
            "the write must persist the canonical render"
        );
        assert_eq!(reparsed.comments.len(), 1, "the comment landed");
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    /// The CAS half: a concurrent external change invalidates
    /// the raw token — the dual gate never weakens the compare-and-swap.
    #[test]
    fn issue_element_edit_rejects_a_superseded_raw_token() {
        let vault = seeded_vault("issue-raw-stale");
        let target_id = seed_issue(&vault, "Raw stale issue");
        let path = crate::issue::find_issue_path(&vault, &target_id).unwrap();
        let canonical = std::fs::read_to_string(&path).unwrap();
        let raw = canonical.replace("type: \"task\"", "type: task");
        assert_ne!(raw, canonical, "the hand edit must change the bytes");
        std::fs::write(&path, &raw).unwrap();
        let raw_token = crate::edit_batch::version_for(&raw);

        // A concurrent writer lands after the caller's read.
        let concurrent = raw.replace("seed body", "concurrent body");
        std::fs::write(&path, &concurrent).unwrap();

        let ops = vec![ElementOp::CommentAdd(CommentAddOp {
            body: "late note".into(),
            reply_to: None,
        })];
        let error = edit_elements(&vault, &target_id, &raw_token, &ops, false, false)
            .expect_err("a superseded raw token must fail stale");
        match error {
            UnifiedEditError::Rejected(rejection) => {
                let reason = rejection.ops[0].reason.as_deref().unwrap_or_default();
                assert!(reason.contains("stale"), "stale verdict: {reason}");
            }
            other => panic!("expected a structured rejection: {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            concurrent,
            "no lost update: the concurrent content is preserved"
        );
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn category_set_on_issue_target_rejects_loudly_not_silently() {
        // The delegated exemption must not let category_set fall
        // through every net at an issue target — a silent Ok outcome
        // with `changed:false`, an empty op list, and NO verdict. The gate
        // must treat it like every other doc-only op: one loud failing
        // verdict (reason names the op, suggestion names the dedicated
        // issue tools), and the wire strings carry no whitespace runs.
        let vault = seeded_vault("cat-issue");
        let target_id = seed_issue(&vault, "Category issue");
        let version = issue_version(&vault, &target_id);
        let ops = vec![ElementOp::CategorySet(crate::element_ops::CategorySetOp {
            category: "projects".into(),
        })];
        let error = edit_elements(&vault, &target_id, &version, &ops, false, false).unwrap_err();
        match error {
            UnifiedEditError::Rejected(rejection) => {
                assert!(!rejection.applied);
                assert_eq!(rejection.ops.len(), 1, "one verdict per input op");
                let verdict = &rejection.ops[0];
                assert!(
                    !verdict.ok,
                    "category_set at an issue target must FAIL loudly"
                );
                let reason = verdict.reason.as_deref().unwrap_or_default();
                assert!(
                    reason.contains("category_set"),
                    "the verdict names the op tag: {reason}"
                );
                let suggestion = verdict.suggestion.as_deref().unwrap_or_default();
                assert!(
                    suggestion.contains("issue_update"),
                    "suggestion names the dedicated issue tools: {suggestion}"
                );
                assert!(
                    !reason.contains("  ") && !suggestion.contains("  "),
                    "wire strings carry no interior whitespace runs: \
                     {reason:?} / {suggestion:?}"
                );
            }
            other => panic!("expected a structured rejection: {other:?}"),
        }
        // Nothing was written: the issue keeps its version token.
        assert_eq!(
            issue_version(&vault, &target_id),
            version,
            "a rejected batch writes nothing"
        );
        let _ = std::fs::remove_dir_all(&vault.root);
    }

    #[test]
    fn category_set_in_mixed_issue_batch_fails_only_itself_with_correct_attribution() {
        // The single-op path and the multi-op path must diagnose the
        // same way: category_set is an unsupported doc-only op at an
        // issue target — NOT a misattributed "runs alone" delegation
        // rejection — and the relationships op keeps its passing
        // verdict while the whole batch still writes nothing.
        let vault = seeded_vault("cat-mixed-issue");
        let other_doc =
            crate::doc::create_doc_with_fields(&vault, "doc", "Mixed target", None, None, &[])
                .expect("seed second doc");
        let target_id = seed_issue(&vault, "Mixed batch issue");
        let version = issue_version(&vault, &target_id);
        let ops = vec![
            ElementOp::RelatedAdd(RelatedAddOp {
                issue: None,
                doc: Some("docs/mixed-target.md".into()),
                uri: None,
                label: Some("mixed doc".into()),
            }),
            ElementOp::CategorySet(crate::element_ops::CategorySetOp {
                category: "projects".into(),
            }),
        ];
        let error = edit_elements(&vault, &target_id, &version, &ops, false, false).unwrap_err();
        match error {
            UnifiedEditError::Rejected(rejection) => {
                assert_eq!(rejection.ops.len(), 2, "one verdict per input op");
                assert!(
                    rejection.ops[0].ok,
                    "the relationships op passes the gate: {:?}",
                    rejection.ops[0]
                );
                assert!(
                    !rejection.ops[1].ok,
                    "category_set fails loudly in the mixed batch"
                );
                let reason = rejection.ops[1].reason.as_deref().unwrap_or_default();
                assert!(
                    reason.contains("category_set") && reason.contains("doc-only"),
                    "the verdict attributes the failure to category_set and names \
                     the doc-only exclusions: {reason}"
                );
                let suggestion = rejection.ops[1].suggestion.as_deref().unwrap_or_default();
                assert!(
                    suggestion.contains("issue_update"),
                    "suggestion names the dedicated issue tools: {suggestion}"
                );
            }
            other => panic!("expected a structured rejection: {other:?}"),
        }
        // All-or-nothing: the passing op is not applied either.
        let issue = crate::issue::read_issue(&vault, &target_id).unwrap();
        assert!(
            !issue.body.contains("[mixed doc]"),
            "a rejected batch never partially applies: {:?}",
            issue.body
        );
        let _ = std::fs::remove_dir_all(&vault.root);
        let _ = other_doc;
    }
}

// ---------------------------------------------------------------------------
// Read cache with file_unchanged stubs
// ---------------------------------------------------------------------------

/// The read cache's entry cap (LRU eviction beyond it).
pub const READ_CACHE_MAX_ENTRIES: usize = 128;

/// The read cache's body-byte cap (LRU eviction beyond it).
pub const READ_CACHE_MAX_BYTES: usize = 512 * 1024;

/// The `file_unchanged` stub: the typed payload a repeated read of the
/// same path/version with a covered span serves instead of re-emitting
/// the body (`unchanged: true`, the served version token, and the prior
/// range). The instruction-file exceptions (`AGENTS.md`-style docs and
/// skill files) never produce it — their staleness stays visible — and
/// only body-emitting views (`full`/`slice`) participate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct FileUnchangedStub {
    /// Always `true` — the `unchanged: true` marker of the stub payload.
    pub unchanged: bool,
    /// Absolute path of the unchanged file.
    pub path: std::path::PathBuf,
    /// The target's frontmatter/issue id, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Display title (frontmatter `title`, first body H1, or the stem).
    pub title: String,
    /// The served version token — identical to a fresh read's.
    pub version: String,
    /// The PRIOR read's served span (full-document coordinates) — the
    /// range the earlier result already carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_range: Option<(usize, usize)>,
}

/// One per-vault, per-path read state: the content hash the read served,
/// the span of lines the result carried (full-document coordinates;
/// `None` for an empty file), the masking mode (`all` — a read with a
/// different masking mode serves a different payload, so it can never be
/// covered by this head), the approximated body bytes, and the LRU
/// tick. One entry per path — the most recent read wins.
struct ReadStateEntry {
    version: String,
    served: Option<(usize, usize)>,
    all: bool,
    bytes: usize,
    tick: u64,
}

static READ_STATE_CACHE: std::sync::LazyLock<
    std::sync::Mutex<
        std::collections::HashMap<PathBuf, std::collections::HashMap<PathBuf, ReadStateEntry>>,
    >,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

static READ_STATE_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Completed cache hits, keyed per vault root (test
/// observability): parallel libtest threads share the process-global
/// cache, so per-vault keys keep one test's stubs out of another's
/// assertions.
#[doc(hidden)]
pub static READ_CACHE_HITS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, u64>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// The completed file-unchanged stub count of one vault's session.
#[must_use]
pub fn read_cache_hits(vault_root: &std::path::Path) -> u64 {
    READ_CACHE_HITS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(vault_root)
        .copied()
        .unwrap_or_default()
}

fn bump_read_cache_hits(vault_root: &std::path::Path) {
    *READ_CACHE_HITS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(vault_root.to_path_buf())
        .or_default() += 1;
}

fn read_state_tick() -> u64 {
    READ_STATE_TICK.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

/// The lock with poison recovery (derived-state map, same discipline as
/// the graph cache).
fn lock_read_state() -> std::sync::MutexGuard<
    'static,
    std::collections::HashMap<PathBuf, std::collections::HashMap<PathBuf, ReadStateEntry>>,
> {
    READ_STATE_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether a path serves the freshness exception: instruction docs and
/// skill files never serve the stub. The constant name list mirrors the
/// evidence (`AGENTS.md` and friends + `SKILL.md`), case-sensitive.
#[must_use]
fn freshness_exempt(path: &std::path::Path) -> bool {
    matches!(
        path.file_name().and_then(std::ffi::OsStr::to_str),
        Some("AGENTS.md" | "CLAUDE.md" | "README.md" | "SKILL.md")
    )
}

/// The served span of a numbered read (full-document coordinates): the
/// line numbers the result CARRIED, not the requested range (hidden
/// lines and the cap shape the real payload).
fn served_span(read: &crate::edit_batch::NumberedRead) -> Option<(usize, usize)> {
    let first = read.lines.first().map(|line| line.number);
    let last = read.lines.last().map(|line| line.number);
    first.zip(last)
}

/// The approximated body bytes a read served (text + terminators).
fn served_bytes(read: &crate::edit_batch::NumberedRead) -> usize {
    read.lines
        .iter()
        .map(|line| line.text.len() + line.terminator.len())
        .sum()
}

/// Store the fresh read's state and enforce the caps (LRU evict).
fn read_cache_store(
    vault_root: &std::path::Path,
    path: std::path::PathBuf,
    version: String,
    served: Option<(usize, usize)>,
    all: bool,
    bytes: usize,
) {
    let tick = read_state_tick();
    let mut cache = lock_read_state();
    let vault_cache = cache.entry(vault_root.to_path_buf()).or_default();
    if let Some(head) = vault_cache.get_mut(&path) {
        head.version = version;
        head.served = served;
        head.all = all;
        head.bytes = bytes;
        head.tick = tick;
    } else {
        vault_cache.insert(
            path,
            ReadStateEntry {
                version,
                served,
                all,
                bytes,
                tick,
            },
        );
    }
    // Evict the least-recently-touched entries while over either cap.
    while vault_cache.len() > READ_CACHE_MAX_ENTRIES
        || vault_cache.values().map(|entry| entry.bytes).sum::<usize>() > READ_CACHE_MAX_BYTES
    {
        let Some(oldest) = vault_cache
            .iter()
            .min_by_key(|(_, entry)| entry.tick)
            .map(|(path, _)| path.clone())
        else {
            break;
        };
        vault_cache.remove(&oldest);
    }
}

/// The outcome of a read-cache lookup: a covered hit with
/// the PRIOR span (the earlier result's payload range — `None` for an
/// empty-file head), or a miss.
enum ReadCacheLookup {
    /// A covered hit; the head's prior served span.
    Hit {
        previous_range: Option<(usize, usize)>,
    },
    /// No entry, older version, or an uncovered span.
    Miss,
}

/// Look up a hit: the head's version equals the would-be-served read's,
/// its masking mode equals the requested `all`, AND that span is fully
/// covered by the head's. Returns the head's PRIOR span on a hit (the
/// earlier result's payload range). An empty-file head (span `None`)
/// only covers another empty read.
fn read_cache_hit(
    vault_root: &std::path::Path,
    path: &std::path::Path,
    version: &str,
    span: Option<(usize, usize)>,
    all: bool,
) -> ReadCacheLookup {
    let mut cache = lock_read_state();
    let Some(vault_cache) = cache.get_mut(vault_root) else {
        return ReadCacheLookup::Miss;
    };
    let Some(head) = vault_cache.get_mut(path) else {
        return ReadCacheLookup::Miss;
    };
    if head.version != version || head.all != all {
        return ReadCacheLookup::Miss;
    }
    let head_span = head.served;
    let covered = match (span, head_span) {
        (None, None) => true,
        (Some((new_lo, new_hi)), Some((lo, hi))) => lo <= new_lo && new_hi <= hi,
        _ => false,
    };
    if !covered {
        return ReadCacheLookup::Miss;
    }
    head.tick = read_state_tick();
    bump_read_cache_hits(vault_root);
    ReadCacheLookup::Hit {
        previous_range: head_span,
    }
}

/// Whether this target's state is cacheable: file-backed targets only —
/// archived issues read record JSONL with no single file identity.
#[must_use]
fn read_cache_target_path(target: &crate::target::Target) -> Option<std::path::PathBuf> {
    match target.kind() {
        TargetKind::ArchivedIssue => None,
        _ => Some(target.path().to_path_buf()),
    }
}

/// Consult the cache for a body-emitting read: on a hit, the typed
/// `file_unchanged` stub carries the PRIOR read's span (the range the
/// earlier result already served); on a miss, the fresh read is stored
/// as the head and `None` returned. `refresh` bypasses the hit check
/// entirely (the documented escape) and re-keys the head. `all` is part
/// of the cache identity: a head served with a different masking mode
/// never covers the request (the payloads differ).
#[expect(
    clippy::too_many_arguments,
    reason = "the stub payload is assembled from the read's own fields (version, span, id, title, bytes, target) plus the refresh/masking policy; a carrier struct would only move the same fields"
)]
fn read_cache_consult(
    vault: &crate::vault::Vault,
    version: &str,
    span: Option<(usize, usize)>,
    id: Option<String>,
    title: String,
    bytes: usize,
    target: &crate::target::Target,
    refresh: bool,
    all: bool,
) -> Option<FileUnchangedStub> {
    let path = read_cache_target_path(target)?;
    if freshness_exempt(&path) {
        return None;
    }
    if refresh {
        // The documented escape — serve the body and re-key
        // the head instead of consulting it. The bypass is not a stub hit.
        read_cache_store(&vault.root, path, version.to_string(), span, all, bytes);
        return None;
    }
    match read_cache_hit(&vault.root, &path, version, span, all) {
        ReadCacheLookup::Hit { previous_range } => Some(FileUnchangedStub {
            unchanged: true,
            path,
            id,
            title,
            version: version.to_string(),
            previous_range,
        }),
        ReadCacheLookup::Miss => {
            read_cache_store(&vault.root, path, version.to_string(), span, all, bytes);
            None
        }
    }
}
