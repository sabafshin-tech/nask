//! Versioned Markdown snapshots and atomic multi-range edits.
//!
//! A [`Snapshot`] freezes one target's bytes, SHA-256 version, line index,
//! structural heading map, and managed protected ranges. [`apply_batch`]
//! resolves every operation against that frozen coordinate system, validates
//! the complete batch, and only then constructs the edited text. Persistence
//! through [`apply_batch_to_target`] delegates typed targets to their existing
//! canonical writers; plain Markdown stays schema-free and has no synthetic
//! history section.
//!
//! Update deltas are minimized, with a multi-span extension: before
//! any validation of the effective ranges, an
//! [`EditKind::Update`] lifts the common character prefix and suffix,
//! then decomposes the remaining interior into a MULTI-SPAN delta —
//! every unchanged interior run (Copy-as-Decode's `Op*` economy,
//! arXiv:2604.18170v1 §2.1) is a gap that is never written, so only
//! the genuinely changed byte ranges are spliced. Identical input
//! becomes a zero-width no-op, and overlap/protection checks see only
//! the bytes actually written (a lifted interior run cannot
//! collide with a sibling edit). An interior beyond the multi-span
//! bound falls back to the single contiguous inner delta (the
//! documented bounded analogue).
//! [`EditKind::Replace`] stays byte-exact ("exactly as supplied").
//!
//! Every batch outcome is diagnosed per operation: both the
//! returned [`BatchResult`] and the [`EditBatchError::Rejected`] failure
//! carry one [`OpVerdict`] per input operation in input order —
//! `{op, kind, ok, reason?, suggestion?}`. Validation happens entirely
//! before any write, so a rejected batch writes zero bytes and leaves
//! the target byte-identical while still reporting which operations are
//! usable. Failures that cannot be attributed to a single operation
//! (output validation, persistence, concurrent staleness) remain
//! whole-batch errors.
//!
//! Artifact gates are DELTA-based: the markdown
//! lint rule and the effective-schema gate (schema violations +
//! Error-severity conformance findings) reject only findings the mutation
//! INTRODUCES. Pre-existing findings are tolerated — a non-conformant
//! document stays editable — and the tolerated set rides
//! [`BatchResult::warnings`] as `rule: message` strings. Structural
//! failures (parse, missing frontmatter, protected ranges, stale
//! versions) stay hard rejects.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::parse::{self, Document};
use crate::target::{
    ProtectedRange, ProtectedRangeKind, ProtectionContext, RegisterMembership, Target, TargetError,
    TargetKind,
};
use crate::vault::Vault;

/// Maximum bytes accepted in one operation payload.
pub const MAX_OPERATION_BYTES: usize = 1_048_576;
/// Maximum bytes accepted in one logical payload line.
pub const MAX_LINE_BYTES: usize = 524_288;
/// Maximum operations accepted in one batch.
pub const MAX_OPERATIONS: usize = 200;

/// A target's immutable read snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    target: Target,
    context: ProtectionContext,
    text: String,
    version: String,
    lines: Vec<SnapshotLine>,
    sections: Vec<SnapshotSection>,
    protected_ranges: Vec<ProtectedRange>,
    frontmatter_classes: BTreeMap<String, crate::target::FieldClass>,
    /// The doc type the read surface serves for this target: the register
    /// entry's declared type for a registered file, else the frontmatter
    /// `type`. Resolved when the snapshot is built, so every read of it
    /// attributes the same type.
    named_type: Option<String>,
    /// The vault root when the snapshot was read from a vault, used to
    /// project a path recovery target vault-relative. `None` for a
    /// text-only snapshot with no vault to project against.
    vault_root: Option<PathBuf>,
}

impl Snapshot {
    /// Build a snapshot from text using the static managed-field registry.
    ///
    /// This constructor is useful for callers that already hold source bytes
    /// and have no vault to consult. It answers with an unregistered
    /// context because it cannot read the register; use [`Snapshot::read`]
    /// when the target's register membership is in hand. The doc type it
    /// serves is therefore the text's own frontmatter `type` — without the
    /// vault a register entry's declared type is unknown.
    /// For an archived issue, `text` is the issue's markdown form (the
    /// record rendered as an issue document); the target's path stays the
    /// archive JSONL path.
    ///
    /// # Errors
    ///
    /// Returns an error when the source cannot be parsed as the target's
    /// Markdown representation.
    pub fn from_text(target: Target, text: &str) -> Result<Self, SnapshotError> {
        validate_source(None, &target, text)?;
        let context = ProtectionContext::new(target.kind(), RegisterMembership::Unregistered);
        let protected_ranges = crate::target::protected_ranges(text, context)
            .map_err(|error| SnapshotError::Source(error.to_string()))?;
        let frontmatter_classes = static_frontmatter_classes(text, target.kind())?;
        Self::build(
            target,
            context,
            text,
            protected_ranges,
            frontmatter_classes,
            frontmatter_str(text, "type"),
            None,
        )
    }

    /// Read a target from disk and build its versioned snapshot.
    ///
    /// The target path is canonicalized and must remain inside the vault.
    /// Protected ranges are resolved for the target's protection context —
    /// its kind and its register membership — with effective vault schema
    /// fields contributing protected frontmatter, and the snapshot carries
    /// that context for its read surfaces. An archived issue's snapshot is
    /// built from its effective record rendered as markdown (the archive
    /// log itself is never read as a Markdown document).
    ///
    /// # Errors
    ///
    /// Returns an error for unsafe paths, I/O failures, or malformed source
    /// text.
    pub fn read(vault: &Vault, target: &Target) -> Result<Self, SnapshotError> {
        let kind = target.kind();
        if kind == TargetKind::ArchivedIssue {
            let Target::ArchivedIssue { id, archive_path } = target else {
                unreachable!("ArchivedIssue target");
            };
            let record = crate::archive::read_archived(vault, id)
                .map_err(|error| SnapshotError::Io(std::io::Error::other(error.to_string())))?
                .ok_or_else(|| {
                    SnapshotError::Source(format!("archived issue {id} not found in the archive"))
                })?;
            let markdown = crate::issue::render_issue(&record);
            let safe = Target::ArchivedIssue {
                id: id.clone(),
                archive_path: fs::canonicalize(archive_path)
                    .unwrap_or_else(|_| archive_path.clone()),
            };
            return Self::from_text(safe, &markdown);
        }
        let (safe_target, path) = canonical_target(vault, target)?;
        // Undecodable content (binary or foreign-encoding
        // imports) errors loudly naming the file — never a byte dump.
        let text = fs::read_to_string(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::InvalidData {
                SnapshotError::NotUtf8 { path: path.clone() }
            } else {
                SnapshotError::Io(error)
            }
        })?;
        validate_source(Some(&vault.root), &safe_target, &text)?;
        let context = safe_target.protection_context(vault);
        let protected_ranges =
            crate::target::protected_ranges_in(vault, &safe_target, context, &text)
                .map_err(|error| SnapshotError::Source(error.to_string()))?;
        let frontmatter_classes = frontmatter_classes_for(vault, &safe_target, &text)?;
        let named_type = crate::doc::named_type_at(
            vault,
            safe_target.path(),
            frontmatter_str(&text, "type").as_deref(),
        );
        Self::build(
            safe_target,
            context,
            &text,
            protected_ranges,
            frontmatter_classes,
            named_type,
            Some(vault.root.clone()),
        )
    }

    /// Return the target represented by this snapshot.
    #[must_use]
    pub const fn target(&self) -> &Target {
        &self.target
    }

    /// Return the protection context carried by this snapshot: the target's
    /// kind and its register membership at read time.
    #[must_use]
    pub const fn protection_context(&self) -> ProtectionContext {
        self.context
    }

    /// Return the target kind.
    #[must_use]
    pub const fn kind(&self) -> TargetKind {
        self.target.kind()
    }

    /// Return the target identity, when one exists.
    #[must_use]
    pub fn identifier(&self) -> Option<&str> {
        self.target.identifier()
    }

    /// The seam's recovery target: the stable identifier when the target
    /// has one, else the path — vault-relative when the snapshot was read
    /// from a vault, otherwise the stored path as given. What a rejected
    /// caller passes back to `read`.
    #[must_use]
    pub fn recovery_target(&self) -> String {
        self.identifier().map_or_else(
            || match &self.vault_root {
                Some(root) => crate::graph::vault_relative_from_root(root, self.path()),
                None => self.path().display().to_string(),
            },
            std::string::ToString::to_string,
        )
    }

    /// Return the target path held by the snapshot.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.target.path()
    }

    /// Return the SHA-256 version token for the frozen bytes.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Return the complete immutable source text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The complete read surface: the frozen bytes as on disk, managed
    /// sections (folded tails) and all frontmatter included. This is the
    /// `include_special: true` read — the full text, byte-identical to
    /// [`Self::text`].
    #[must_use]
    pub fn read_complete(&self) -> &str {
        &self.text
    }

    /// The compact read surface (the default read): managed sections are
    /// not rendered — their spans are replaced by HTML-comment markers
    /// carrying the count and the dedicated tool pointer. The body stays
    /// lint-clean markdown; [`Self::read_complete`] restores the full
    /// text. A context that owns no managed section — plain Markdown and
    /// any register entry — has nothing to compact, so the compact surface
    /// is the full text.
    #[must_use]
    pub fn read_compact(&self) -> String {
        if !self.context.owns_managed_sections() {
            return self.text.clone();
        }
        let Ok((frontmatter, body)) = parse::parse_frontmatter(&self.text) else {
            return crate::fold::compact_read_body(&self.text, self.context);
        };
        let compact_body = crate::fold::compact_read_body(body, self.context);
        let Some(frontmatter) = frontmatter else {
            return compact_body;
        };
        let filtered = frontmatter
            .into_iter()
            .filter(|(name, _)| {
                name.as_str()
                    .and_then(|name| self.frontmatter_classes.get(name))
                    .is_some_and(|class| *class == crate::target::FieldClass::Custom)
            })
            .collect::<serde_yaml::Mapping>();
        render_compact_document(&filtered, &compact_body)
    }

    /// The frontmatter fields of the snapshot for the chosen read mode.
    ///
    /// With `include_special = false` (the default read) only
    /// custom/template-declared fields are returned — identity
    /// (`id`), auto (`created`/`updated`...), and issue-workflow
    /// fields are excluded by the registry
    /// ([`crate::target::classify_field`]). With `include_special =
    /// true` every field is returned in structured form, classified.
    #[must_use]
    pub fn frontmatter_fields(&self, include_special: bool) -> Vec<FrontmatterField> {
        let kind = self.kind();
        let Some(mapping) = crate::parse::parse_frontmatter(&self.text)
            .ok()
            .and_then(|(fm, _)| fm)
        else {
            return Vec::new();
        };
        let _ = kind;
        let mut out = Vec::new();
        for (name, value) in mapping {
            let Some(name) = name.as_str() else { continue };
            let class = self
                .frontmatter_classes
                .get(name)
                .copied()
                .unwrap_or_else(|| crate::target::classify_field(kind, name));
            if !include_special && class != crate::target::FieldClass::Custom {
                continue;
            }
            let value = crate::parse::render_frontmatter_value(&value);
            out.push(FrontmatterField {
                name: name.to_string(),
                class,
                value,
            });
        }
        out
    }

    /// Return numbered lines with byte offsets and protection metadata.
    #[must_use]
    pub fn lines(&self) -> &[SnapshotLine] {
        &self.lines
    }

    /// Return the structural heading map in document order.
    #[must_use]
    pub fn sections(&self) -> &[SnapshotSection] {
        &self.sections
    }

    /// Return managed protected ranges as half-open byte offsets.
    #[must_use]
    pub fn protected_ranges(&self) -> &[ProtectedRange] {
        &self.protected_ranges
    }

    fn build(
        target: Target,
        context: ProtectionContext,
        text: &str,
        protected_ranges: Vec<ProtectedRange>,
        frontmatter_classes: BTreeMap<String, crate::target::FieldClass>,
        named_type: Option<String>,
        vault_root: Option<PathBuf>,
    ) -> Result<Self, SnapshotError> {
        let body_start = parse::parse_frontmatter(text)
            .map_err(|error| SnapshotError::Source(error.to_string()))?
            .1;
        let body_offset = text.len() - body_start.len();
        let sections = build_sections(
            body_start,
            body_offset,
            text,
            crate::edit_ops::SpanOwnership::for_context(context),
        );
        // The ONE line-model splitter.
        let ranges = crate::line_edit::byte_ranges(text);
        let lines = ranges
            .iter()
            .enumerate()
            .map(|(index, &(start, end))| {
                let mut text_end = end;
                if text.as_bytes().get(text_end.saturating_sub(1)) == Some(&b'\n') {
                    text_end -= 1;
                    if text.as_bytes().get(text_end.saturating_sub(1)) == Some(&b'\r') {
                        text_end -= 1;
                    }
                }
                let line_text = text[start..text_end].to_string();
                let protected = protected_ranges
                    .iter()
                    .any(|range| range.overlaps(start, end));
                let section = sections
                    .iter()
                    .filter(|section| start >= section.start && start < section.end)
                    .max_by_key(|section| section.path.len())
                    .map(|section| section.path.clone());
                SnapshotLine {
                    number: index + 1,
                    start,
                    end,
                    text: line_text,
                    protected,
                    section,
                }
            })
            .collect();
        Ok(Self {
            target,
            context,
            text: text.to_string(),
            version: version_for(text),
            lines,
            sections,
            protected_ranges,
            frontmatter_classes,
            named_type,
            vault_root,
        })
    }

    fn section_range(&self, path: &[String]) -> Option<(usize, usize)> {
        self.sections
            .iter()
            .find(|section| section.path == path)
            .map(|section| (section.start, section.end))
    }

    /// The numbered read surface: 1-based lines in
    /// full-document coordinates with byte-exact text plus its
    /// terminator marker, the deepest structural `section` path, the
    /// `protected` flag, and the SHA-256 `version` token — the read side
    /// of the versioned edit loop.
    ///
    /// Lines inside managed protected sections (`## History` /
    /// `## Comments`, folded or bare, summary-clause form included) and
    /// managed frontmatter field lines (identity/auto/schema fields per
    /// the managed registry) are hidden unless `include_all` is set, in
    /// which case they appear flagged `protected`. Frontmatter fences
    /// stay visible — they bound the custom-field block — flagged
    /// `protected`.
    ///
    /// Without a `range` the result is capped at
    /// [`NUMBERED_READ_MAX_LINES`] lines and reports `truncated` when
    /// the cap cut it; an explicit `range` disables the cap and must be
    /// 1-based with `lo <= hi` within the document (out-of-bounds is a
    /// loud error naming the line count).
    ///
    /// The returned `version` is the snapshot's own SHA-256 token: a
    /// subsequent [`EditBatch`] bound to it applies atomically, and a
    /// stale token fails with the typed [`EditBatchError::Precondition`].
    ///
    /// # Errors
    ///
    /// [`NumberedReadError::InvalidRange`] for degenerate ranges and
    /// [`NumberedReadError::OutOfBounds`] when the range exceeds the
    /// snapshot's line count.
    pub fn numbered_read(
        &self,
        range: Option<(usize, usize)>,
        include_all: bool,
    ) -> Result<NumberedRead, NumberedReadError> {
        let total = self.lines.len();
        if let Some((lo, hi)) = range {
            if lo < 1 || hi < lo {
                return Err(NumberedReadError::InvalidRange { lo, hi });
            }
            if hi > total {
                return Err(NumberedReadError::OutOfBounds { lo, hi, total });
            }
        }
        // Managed sections and managed frontmatter fields are the hidden
        // surface: `## History` / `## Comments` (folded or bare,
        // summary-clause form included) plus managed frontmatter field
        // lines — the default read
        // (managed frontmatter hidden, custom fields + bounding fences
        // retained). Other protected ranges (frontmatter fences) stay
        // visible, flagged `protected`.
        let hidden = self
            .protected_ranges
            .iter()
            .filter(|protected| {
                matches!(
                    protected.kind,
                    ProtectedRangeKind::Section(_) | ProtectedRangeKind::FrontmatterField(_)
                )
            })
            .map(|protected| (protected.start, protected.end))
            .collect::<Vec<_>>();
        // The payload NAMES the hidden managed surface — one
        // entry per hidden range with what it is and where it lives, so
        // a protected History tail is distinguishable from a gap the
        // caller should worry about, without consulting the guide. With
        // `include_all` nothing is hidden from this payload, so the
        // list stays empty (omitted from the wire shape).
        let hidden_ranges = self.hidden_range_entries(&hidden, include_all);
        let mut lines = Vec::new();
        let mut line_truncations = 0usize;
        for line in &self.lines {
            if let Some((lo, hi)) = range
                && (line.number < lo || line.number > hi)
            {
                continue;
            }
            let in_hidden = hidden
                .iter()
                .any(|&(start, end)| start < line.end && line.start < end);
            if in_hidden && !include_all {
                continue;
            }
            let (raw_text, terminator) = split_line_terminator(&self.text[line.start..line.end]);
            let (text, text_truncated) = cap_line_text(raw_text);
            if text_truncated {
                line_truncations += 1;
            }
            lines.push(NumberedLine {
                number: line.number,
                text,
                text_truncated,
                terminator: terminator.to_string(),
                section: line.section.as_ref().map(|path| path.join(" > ")),
                protected: line.protected,
            });
        }
        let truncated = range.is_none() && lines.len() > NUMBERED_READ_MAX_LINES;
        if truncated {
            lines.truncate(NUMBERED_READ_MAX_LINES);
        }
        // Distinct actionable outcomes for the degenerate
        // shapes — an empty file, a whitespace-only file, and an
        // oversized document each carry an explicit note (soft signals,
        // never hard failures). Bounds errors are already loud above.
        let note = degenerate_read_note(&self.text, total);
        // The manifest names its own recovery — one
        // payload-level pointer naming the `all` flag, the comments
        // tool for the thread, and the `elements` tool for the other
        // structured inventories, present exactly when content is hidden.
        let hidden_hint = (!hidden_ranges.is_empty()).then(|| {
            "hidden managed content is served on demand: re-read with all: true to \
             include these lines (each flagged protected), or use the comments tool \
             for the comment thread and the elements tool for the other structured \
             inventories (view: related, view: subtask)"
                .to_string()
        });
        Ok(NumberedRead {
            id: self.identifier().map(str::to_string),
            path: self.path().to_path_buf(),
            doc_type: self.named_type.clone(),
            title: read_title(&self.text, self.path()),
            // The entity's status rides the payload
            // (issues always carry one; docs when present) — inferring
            // it from the path (`issues/in_progress/...`) or a `list`
            // call is one avoidable round-trip.
            status: frontmatter_str(&self.text, "status"),
            version: self.version.clone(),
            total_lines: total,
            lines_shown: lines.len(),
            truncated,
            range,
            hidden: hidden_ranges,
            hidden_hint,
            note,
            line_truncations,
            lines,
        })
    }
}

/// Default cap for a numbered read without an explicit range.
pub const NUMBERED_READ_MAX_LINES: usize = 2_048;

/// Per-line character cap on the numbered read (the VS Code
/// `readFileTool` precedent): a single 10k-char line (minified code,
/// base64, a giant table cell) must not blow an agent turn's context
/// budget. Capped lines carry `text_truncated: true`; the CLI renders a
/// ` [truncated]` marker.
pub const NUMBERED_READ_MAX_LINE_CHARS: usize = 2_000;

/// The soft size guard: documents over ~1 MiB read fine but
/// carry a size warning note with the pagination pointer — a warning,
/// never a hard failure.
pub const NUMBERED_READ_SOFT_SIZE_BYTES: usize = 1024 * 1024;

impl Snapshot {
    /// The hidden-surface payload: one entry per hidden managed
    /// range naming what it is and where it lives, so a protected History
    /// tail is distinguishable from a gap the caller should worry about.
    /// With `include_all` nothing is hidden — the list stays empty.
    fn hidden_range_entries(
        &self,
        hidden: &[(usize, usize)],
        include_all: bool,
    ) -> Vec<HiddenRange> {
        let mut entries = Vec::new();
        if include_all {
            return entries;
        }
        for &(start, end) in hidden {
            let covered = self
                .lines
                .iter()
                .filter(|line| start < line.end && line.start < end)
                .map(|line| line.number);
            let line_bounds = match (covered.clone().min(), covered.max()) {
                (Some(first), Some(last)) => (first, last),
                _ => continue,
            };
            let protected = self
                .protected_ranges
                .iter()
                .find(|candidate| candidate.start == start && candidate.end == end)
                .map(|protected| &protected.kind);
            let (kind, name) = match protected {
                Some(ProtectedRangeKind::Section(section)) => {
                    ("section", managed_section_title(*section))
                }
                Some(ProtectedRangeKind::FrontmatterField(name)) => ("frontmatter", name.as_str()),
                _ => continue,
            };
            entries.push(HiddenRange {
                kind: kind.to_string(),
                name: name.to_string(),
                lines: line_bounds,
            });
        }
        entries
    }
}

/// `skip_serializing_if` helper: zero-valued counters stay off the wire.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires fn(&usize) -> bool"
)]
const fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// Cap a raw line's text for emission: the capped text plus
/// whether it was cut. Byte coordinates stay untouched — edits address
/// the original text, the capped view is display-only.
fn cap_line_text(raw: &str) -> (String, bool) {
    if raw.chars().count() > NUMBERED_READ_MAX_LINE_CHARS {
        (
            raw.chars().take(NUMBERED_READ_MAX_LINE_CHARS).collect(),
            true,
        )
    } else {
        (raw.to_string(), false)
    }
}

/// The soft-guard note for a numbered read: distinct
/// actionable signals for an empty file, a whitespace-only file, and an
/// oversized document. `None` for a normal read.
fn degenerate_read_note(text: &str, total: usize) -> Option<String> {
    if text.trim().is_empty() && total == 0 {
        Some("(the file exists, but is empty)".to_string())
    } else if text.trim().is_empty() {
        Some("(the file exists, but contains only whitespace)".to_string())
    } else if text.len() > NUMBERED_READ_SOFT_SIZE_BYTES {
        Some(format!(
            "the file is {} bytes — prefer a --range/section slice over the full read",
            text.len()
        ))
    } else {
        None
    }
}

/// One line in the numbered read surface.
///
/// The Rust fields carry full fidelity for the renderers; the SERIALIZED
/// payload applies the wire projection (the shared `serialize_slim_lines`
/// serializer): `terminator` is emitted only when it is not `"\n"`
/// (absent means LF), `section` is emitted only when it changes (absent
/// means carry forward from the previous emitted line; explicit `null`
/// means no section; the first emitted line always carries its value),
/// and `protected` is emitted only when true. A consumer reconstructs
/// the byte-exact text as `text + terminator.unwrap_or("\n")`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct NumberedLine {
    /// 1-based line number in the full snapshot text — the coordinate
    /// space edit batches address. Always emitted.
    pub number: usize,
    /// Line content without the terminator. Capped at
    /// [`NUMBERED_READ_MAX_LINE_CHARS`] characters — the
    /// `text_truncated` flag marks the cut.
    pub text: String,
    /// Whether `text` was capped (the line exceeded
    /// [`NUMBERED_READ_MAX_LINE_CHARS`]); absent from the wire when
    /// false. The byte coordinates stay full-fidelity — the edit surface
    /// addresses the original text, never the capped view.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text_truncated: bool,
    /// The terminator marker: `"\n"`, `"\r\n"`, or empty at EOF. On the
    /// wire it is emitted only when it is not `"\n"` — an absent field
    /// means the LF default.
    pub terminator: String,
    /// The deepest structural section containing the line, as a
    /// `Parent > Child` path; `None` outside any heading section. On the
    /// wire it is emitted only when the section CHANGES from the
    /// previous emitted line; an absent field carries the previous value
    /// forward.
    pub section: Option<String>,
    /// Whether the line intersects a protected range (managed section,
    /// frontmatter fence, or managed frontmatter field). On the wire it
    /// is emitted only when true.
    pub protected: bool,
}

/// The wire projection of one [`NumberedLine`]: the wire emission rules
/// applied per line, with the `section` state (`Carried` is skipped by
/// the field's `skip_serializing_if`; `Absent` serializes as `null`).
#[derive(serde::Serialize)]
struct WireLine<'a> {
    number: usize,
    text: &'a str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    text_truncated: bool,
    #[serde(skip_serializing_if = "is_lf_terminator")]
    terminator: &'a str,
    #[serde(skip_serializing_if = "WireSection::is_carried")]
    section: WireSection<'a>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    protected: bool,
}

/// The `section` slot of a wire line: three states, because "absent"
/// (carry forward) and "explicit `null`" (no section) differ on the
/// wire even though both are `None` in the Rust DTO.
enum WireSection<'a> {
    /// Same section as the previous emitted line — omitted.
    Carried,
    /// Outside any heading section — explicit `null`.
    Absent,
    /// The section changed at this line — the `Parent > Child` path.
    At(&'a str),
}

impl WireSection<'_> {
    /// `skip_serializing_if` predicate: carried sections stay off the
    /// wire.
    const fn is_carried(&self) -> bool {
        matches!(self, Self::Carried)
    }
}

impl serde::Serialize for WireSection<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Carried | Self::Absent => serializer.serialize_none(),
            Self::At(path) => serializer.serialize_str(path),
        }
    }
}

/// `skip_serializing_if` predicate: the default LF terminator stays off
/// the wire — the consumer reconstructs `text + "\n"`.
fn is_lf_terminator(terminator: &&str) -> bool {
    *terminator == "\n"
}

/// Serialize the numbered lines with the wire contract applied: the
/// `terminator`/`protected` slimming is per-line (see `WireLine`), and
/// `section` rides only on a change of value — the first emitted line
/// always carries its section, an explicit `null` marks the transition
/// OUT of a section, and absent means "same as the previous emitted
/// line".
///
/// `pub(crate)`: the shared projection behind the `serialize_with`
/// attribute of every payload embedding [`NumberedLine`] (the numbered
/// read and the unified `read` slice).
pub(crate) fn serialize_slim_lines<S: serde::Serializer>(
    lines: &[NumberedLine],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeSeq as _;
    let mut sequence = serializer.serialize_seq(Some(lines.len()))?;
    let mut previous: Option<&str> = None;
    for (index, line) in lines.iter().enumerate() {
        let current = line.section.as_deref();
        let section = if index == 0 || current != previous {
            match current {
                Some(path) => WireSection::At(path),
                None => WireSection::Absent,
            }
        } else {
            WireSection::Carried
        };
        previous = current;
        sequence.serialize_element(&WireLine {
            number: line.number,
            text: &line.text,
            text_truncated: line.text_truncated,
            terminator: &line.terminator,
            section,
            protected: line.protected,
        })?;
    }
    sequence.end()
}

/// One hidden managed range of the numbered read: what is hidden
/// (`kind: section` for a managed History/Comments tail,
/// `frontmatter` for a managed field), its managed name, and the
/// 1-based inclusive line span in full-document coordinates. The
/// payload reports this only for the spans hidden FROM the payload —
/// with `all: true` nothing is hidden and `hidden` stays empty (and is
/// omitted from the wire shape).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct HiddenRange {
    /// The hidden-surface category: `section` or `frontmatter`.
    pub kind: String,
    /// Which managed surface: the section title (`History`, `Comments`)
    /// or the managed field name (`id`, `created`, ...).
    pub name: String,
    /// The hidden 1-based inclusive line span `[lo, hi]` in
    /// full-document coordinates.
    pub lines: (usize, usize),
}

/// The display title of a managed section (`History`, `Comments`,
/// `Related`, `Subtasks`) — the payload-facing name.
const fn managed_section_title(section: crate::target::ManagedSection) -> &'static str {
    match section {
        crate::target::ManagedSection::History => "History",
        crate::target::ManagedSection::Comments => "Comments",
        crate::target::ManagedSection::Related => "Related",
        crate::target::ManagedSection::Subtasks => "Subtasks",
    }
}

/// The numbered read surface of a [`Snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct NumberedRead {
    /// The target's identity: the frontmatter id when it has one; absent
    /// for a register entry, whose register key is its identity.
    pub id: Option<String>,
    /// Vault-relative `/`-separated path of the target file on the unified
    /// read surface (the read seam projects it); a direct
    /// [`Snapshot::numbered_read`] call carries the snapshot's stored
    /// canonical path.
    pub path: PathBuf,
    /// The doc type the target names: the register entry's declared type
    /// for a registered file, else the frontmatter `type`.
    pub doc_type: Option<String>,
    /// Display title: frontmatter `title`, first body H1, or the file
    /// stem (mirrors `doc::display_title`).
    pub title: String,
    /// Frontmatter `status`, when present — for issues the entity's
    /// workflow state; for docs a custom field when the frontmatter
    /// carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// SHA-256 version token of the frozen bytes; bind an edit batch
    /// with it.
    pub version: String,
    /// Total lines in the snapshot (full-document coordinates).
    pub total_lines: usize,
    /// Number of lines in `lines` (after hidden filtering and cap).
    pub lines_shown: usize,
    /// True when the default [`NUMBERED_READ_MAX_LINES`] cap cut the
    /// result (no `range` was given).
    pub truncated: bool,
    /// The requested 1-based inclusive range, as given; omitted when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<(usize, usize)>,
    /// The managed surface hidden from `lines`, named per range —
    /// empty (omitted from the wire shape) whenever nothing is hidden
    /// from this payload (`all: true`, plain Markdown, or a slab
    /// without a managed surface).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<HiddenRange>,
    /// Payload-level pointer to the escape hatches that serve the
    /// hidden managed surface: when `hidden` is non-empty this names
    /// `all: true` (re-read with the managed lines included, flagged
    /// `protected`) and the structured inventories' reads (the comments
    /// tool; the `elements` tool's `related`/`subtask` views) —
    /// so an agent that sees less than it expected is told how to get
    /// it. Absent from the wire when nothing is hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_hint: Option<String>,
    /// Soft guard note: an explicit signal for an empty
    /// file ("(the file exists, but is empty)"), a whitespace-only
    /// file, or an oversized document (a size warning with the
    /// pagination pointer). Absent from the wire for a normal read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// How many lines were capped by the per-line character limit;
    /// each capped line also carries `text_truncated`.
    /// Absent from the wire when nothing was capped.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub line_truncations: usize,
    /// The lines, in document order — serialized per the wire
    /// projection (the shared `serialize_slim_lines` serializer).
    #[serde(serialize_with = "serialize_slim_lines")]
    pub lines: Vec<NumberedLine>,
}

/// Errors from a numbered read.
#[derive(Debug, Error)]
pub enum NumberedReadError {
    /// The range is degenerate: `lo` is 0 or `hi < lo`.
    #[error("invalid line range {lo}..={hi}: ranges are 1-based with lo <= hi")]
    InvalidRange {
        /// First line, 1-based.
        lo: usize,
        /// Last line, 1-based.
        hi: usize,
    },
    /// The range exceeds the document.
    #[error("line range {lo}..={hi} is out of bounds: the document has {total} lines")]
    OutOfBounds {
        /// First line, 1-based.
        lo: usize,
        /// Last line, 1-based.
        hi: usize,
        /// The snapshot's total line count.
        total: usize,
    },
}

/// One numbered line in a [`Snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotLine {
    /// The external 1-based line number.
    pub number: usize,
    /// Inclusive byte offset in the snapshot text.
    pub start: usize,
    /// Exclusive byte offset, including a trailing line terminator when one
    /// exists.
    pub end: usize,
    /// Line content without `\n` or `\r\n`.
    pub text: String,
    /// Whether the line intersects a managed protected range.
    pub protected: bool,
    /// The deepest structural section containing the line, if any.
    pub section: Option<Vec<String>>,
}

/// One frontmatter field of a [`Snapshot`] read surface, classified by
/// the shared managed-field registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterField {
    /// The field name as written.
    pub name: String,
    /// The registry classification (identity/auto/workflow/template/custom).
    pub class: crate::target::FieldClass,
    /// The canonical YAML rendering of the value (trailing newline
    /// stripped).
    pub value: String,
}

/// One structural Markdown heading range in a [`Snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotSection {
    /// Root-anchored heading path.
    pub path: Vec<String>,
    /// Markdown heading level.
    pub level: u8,
    /// Inclusive byte offset in the complete snapshot text.
    pub start: usize,
    /// Exclusive byte offset at the next same-or-higher heading or EOF.
    pub end: usize,
    /// 1-based first line of the section.
    pub start_line: usize,
    /// 1-based last line covered by the section.
    pub end_line: usize,
}

/// The address space used by one edit operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditTarget {
    /// Inclusive 1-based line range. For insertion, `start == end` is the
    /// insertion point before that line; `line_count + 1` addresses EOF unless
    /// EOF is the boundary of a protected managed section.
    Lines {
        /// First line, 1-based.
        start: usize,
        /// Last line, 1-based and inclusive.
        end: usize,
    },
    /// Half-open UTF-8 byte range in the immutable source.
    Bytes {
        /// Inclusive byte offset.
        start: usize,
        /// Exclusive byte offset.
        end: usize,
    },
    /// Root-anchored heading path resolved to its section byte range.
    Section {
        /// Heading titles from the root heading to the selected section.
        path: Vec<String>,
    },
}

/// The mutation operation applied to a resolved range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub enum EditKind {
    /// Insert payload at a zero-width line or byte position.
    Insert,
    /// Replace the selected range while preserving line-range termination.
    Update,
    /// Replace the selected range with the payload exactly as supplied.
    Replace,
    /// Delete the selected range.
    Delete,
}

/// One structured verdict for a single batch operation: the
/// operation identity (`op`, `kind`), whether it passed validation, and
/// — on failure — what went wrong plus a recovery suggestion. Verdict
/// order always matches the batch's input order; pass verdicts omit
/// `reason` and `suggestion`. The shape is serializable and stable so
/// downstream verification reports and telemetry can consume it
/// directly.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct OpVerdict {
    /// Zero-based position of the operation in the batch's input order.
    pub op: usize,
    /// The operation kind.
    pub kind: EditKind,
    /// Whether the operation passed validation.
    pub ok: bool,
    /// What failed. Omitted on pass verdicts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// How to recover. Omitted on pass verdicts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

impl OpVerdict {
    /// A passing verdict for `op`.
    #[must_use]
    pub const fn pass(op: usize, kind: EditKind) -> Self {
        Self {
            op,
            kind,
            ok: true,
            reason: None,
            suggestion: None,
        }
    }

    /// A failing verdict with its reason and recovery suggestion.
    #[must_use]
    pub fn fail(
        op: usize,
        kind: EditKind,
        reason: impl Into<String>,
        suggestion: impl Into<String>,
    ) -> Self {
        Self {
            op,
            kind,
            ok: false,
            reason: Some(reason.into()),
            suggestion: Some(suggestion.into()),
        }
    }
}

/// Render a batch rejection: the summary line plus one
/// FAILED row per failing verdict. This backs the error `Display` and is
/// available to downstream consumers that only want the text form. Kind
/// names are lowercase, matching the CLI verdict table.
#[must_use]
pub fn render_rejection(verdicts: &[OpVerdict]) -> String {
    let total = verdicts.len();
    let failed = verdicts.iter().filter(|verdict| !verdict.ok).count();
    let mut text =
        format!("batch rejected: {failed} of {total} operation(s) failed; no bytes written");
    for verdict in verdicts.iter().filter(|verdict| !verdict.ok) {
        let _ = write!(
            text,
            " op {} {} failed: {}; suggestion: {}",
            verdict.op,
            kind_name(verdict.kind),
            verdict.reason.as_deref().unwrap_or("unknown failure"),
            verdict.suggestion.as_deref().unwrap_or("none"),
        );
    }
    text
}

/// The lowercase kind name used by the rejection renderer and the CLI
/// verdict table (`insert | update | replace | delete`).
#[must_use]
pub const fn kind_name(kind: EditKind) -> &'static str {
    match kind {
        EditKind::Insert => "insert",
        EditKind::Update => "update",
        EditKind::Replace => "replace",
        EditKind::Delete => "delete",
    }
}

/// One atomic edit operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditOperation {
    /// The operation kind.
    pub kind: EditKind,
    /// The range or structural selector.
    pub target: EditTarget,
    /// Replacement or insertion payload. Delete operations ignore it but
    /// still reject an oversized payload.
    pub text: String,
}

impl EditOperation {
    /// Construct an insert operation.
    #[must_use]
    pub fn insert(target: EditTarget, text: impl Into<String>) -> Self {
        Self {
            kind: EditKind::Insert,
            target,
            text: text.into(),
        }
    }

    /// Construct an update operation.
    #[must_use]
    pub fn update(target: EditTarget, text: impl Into<String>) -> Self {
        Self {
            kind: EditKind::Update,
            target,
            text: text.into(),
        }
    }

    /// Construct a replace operation.
    #[must_use]
    pub fn replace(target: EditTarget, text: impl Into<String>) -> Self {
        Self {
            kind: EditKind::Replace,
            target,
            text: text.into(),
        }
    }

    /// Construct a delete operation.
    #[must_use]
    pub const fn delete(target: EditTarget) -> Self {
        Self {
            kind: EditKind::Delete,
            target,
            text: String::new(),
        }
    }
}

/// A batch tied to one exact snapshot version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditBatch {
    /// Version token returned by the source snapshot.
    pub expected_version: String,
    /// Operations expressed in the original snapshot coordinates.
    pub operations: Vec<EditOperation>,
}

impl EditBatch {
    /// Construct a batch for one expected version.
    #[must_use]
    pub fn new(expected_version: impl Into<String>, operations: Vec<EditOperation>) -> Self {
        Self {
            expected_version: expected_version.into(),
            operations,
        }
    }
}

/// The result of a validated batch application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchResult {
    /// Resulting text before or after persistence.
    pub text: String,
    /// SHA-256 version of [`Self::text`].
    pub version: String,
    /// Whether the resulting bytes differ from the source snapshot.
    pub changed: bool,
    /// Number of operations in the applied batch.
    pub operation_count: usize,
    /// Operation kinds in caller order.
    pub kinds: Vec<EditKind>,
    /// One passing verdict per applied operation, in caller order.
    pub ops: Vec<OpVerdict>,
    /// The canonical history action when persistence added one entry.
    ///
    /// This is `None` for plain Markdown and for doc types whose effective
    /// `doc_sections:` policy disables the managed History section. Those
    /// types intentionally do not receive a synthetic audit section.
    pub history_entry: Option<String>,
    /// The artifact findings the mutation INTRODUCED, as structured
    /// warnings (the delta: markdown, schema, and Error-severity
    /// conformance findings); empty for the pure in-memory apply (no
    /// vault context) and for an edit that introduced nothing. The
    /// payload bounds the list (`warnings_count`/`warnings_truncated`).
    pub warnings: Vec<crate::warning::Warning>,
    /// Byte spans of the pre-edit text the resolved operations replaced —
    /// the conservation guard's attribution when the persisted text is
    /// re-checked (the render/normalize step runs after the spans are
    /// known).
    pub(crate) addressed_spans: Vec<std::ops::Range<usize>>,
    target_kind: TargetKind,
}

impl BatchResult {
    /// Return the target kind whose snapshot was edited.
    #[must_use]
    pub const fn kind(&self) -> TargetKind {
        self.target_kind
    }
}

/// Errors returned before an edit can mutate any bytes.
///
/// Per-operation validation failures (stale token, payload limits,
/// invalid ranges, overlaps, protected content) are collected into
/// [`EditBatchError::Rejected`] with one [`OpVerdict`] per operation
/// instead of failing on the first bad operation. Failures
/// that cannot be attributed to a single operation stay whole-batch.
#[derive(Debug, Error)]
pub enum EditBatchError {
    /// The batch was rejected before anything was written: `verdicts`
    /// carries one structured verdict per input operation in input
    /// order, each failure with its reason and recovery suggestion
    /// The target is byte-identical after this error.
    #[error("{}", render_rejection(verdicts))]
    Rejected {
        /// One verdict per input operation, in input order.
        verdicts: Vec<OpVerdict>,
    },
    /// A mutation precondition failed (the ONE policy seam,
    /// [`crate::mutation`]): the caller's token was absent (typed
    /// `precondition_required`) or stale (`precondition_failed`),
    /// carrying the current token and the named recovery call.
    #[error(transparent)]
    Precondition(#[from] crate::mutation::PreconditionError),
    /// The batch exceeds the operation cap (a batch-shape usage error,
    /// not attributable to any single operation).
    #[error("batch contains {actual} operations; maximum is {max}")]
    TooManyOperations {
        /// Supplied operation count.
        actual: usize,
        /// Maximum allowed count.
        max: usize,
    },
    /// The source cannot be parsed after an otherwise valid batch (the
    /// composed output fails parse/lint/schema checks; not attributable
    /// to one operation).
    #[error("edited output failed validation: {0}")]
    InvalidOutput(String),
    /// Snapshot loading failed during a persisted edit.
    #[error("could not refresh target snapshot: {0}")]
    Snapshot(String),
    /// Persistence failed after the pure batch was constructed.
    #[error("could not persist batch edit: {0}")]
    Persist(String),
}

/// Compute the stable SHA-256 version token for source bytes.
#[must_use]
pub fn version_for(text: &str) -> String {
    use std::fmt::Write as _;
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("sha256:{hex}")
}

/// Split a line's raw bytes into its content and terminator marker.
///
/// The marker is `"\n"` for LF lines, `"\r\n"` for CRLF lines, and
/// empty for the final line of a document that lacks a trailing
/// newline — the numbered read's `terminator` field.
fn split_line_terminator(line: &str) -> (&str, &str) {
    if let Some(content) = line.strip_suffix('\n') {
        if let Some(content) = content.strip_suffix('\r') {
            (content, "\r\n")
        } else {
            (content, "\n")
        }
    } else {
        (line, "")
    }
}

/// The string value of a frontmatter field, when present.
fn frontmatter_str(text: &str, name: &str) -> Option<String> {
    crate::parse::parse_frontmatter(text)
        .ok()
        .and_then(|(frontmatter, _)| frontmatter)
        .and_then(|mapping| {
            mapping
                .get(serde_yaml::Value::String(name.to_string()))
                .and_then(serde_yaml::Value::as_str)
                .map(str::to_string)
        })
}

/// The display title of a snapshot's text: frontmatter `title`, first
/// body H1, or the file stem (mirrors `doc::display_title`).
fn read_title(text: &str, path: &Path) -> String {
    if let Some(title) = frontmatter_str(text, "title")
        && !title.is_empty()
    {
        return title;
    }
    let body = crate::parse::parse_frontmatter(text).map_or(text, |(_, body)| body);
    if let Some(heading) = crate::parse::flat_headings(body)
        .into_iter()
        .find(|heading| heading.level == 1)
    {
        return heading.title;
    }
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("doc")
        .to_string()
}

/// Apply a complete batch to an immutable snapshot without writing it.
///
/// All ranges are resolved against the original bytes. Validation, overlap,
/// protection, payload limits, and output parsing happen before the returned
/// text is constructed, so a failed batch cannot produce a partial result.
///
/// # Errors
///
/// Returns [`EditBatchError`] for stale versions, invalid ranges, overlap,
/// protected content, payload limits, or invalid edited Markdown.
pub fn apply_batch(snapshot: &Snapshot, batch: &EditBatch) -> Result<BatchResult, EditBatchError> {
    let rules = crate::lint::MarkdownRules::default();
    apply_batch_with_rules(
        snapshot,
        batch,
        &rules,
        crate::conformance::ConformanceWrites::Report,
        &snapshot.target.path().display().to_string(),
    )
}

/// Classify every operation against a snapshot without applying it:
/// payload limits, target resolution, protection, and
/// pairwise overlaps are checked per operation and reported as verdicts
/// in input order. Read-only: no text is produced and no version token
/// is consulted.
#[must_use]
pub fn classify_batch(snapshot: &Snapshot, operations: &[EditOperation]) -> Vec<OpVerdict> {
    classify_and_resolve(snapshot, operations).0
}

/// The full classification pass behind [`classify_batch`] and
/// [`apply_batch_with_rules`]: verdicts for every operation plus the
/// resolved ranges (populated only when every operation passed).
fn classify_and_resolve(
    snapshot: &Snapshot,
    operations: &[EditOperation],
) -> (Vec<OpVerdict>, Vec<ResolvedOperation>) {
    let mut verdicts = Vec::with_capacity(operations.len());
    let mut resolved = Vec::with_capacity(operations.len());
    for (index, operation) in operations.iter().enumerate() {
        let outcome = check_payload(operation)
            .and_then(|()| resolve_target(snapshot, operation))
            .and_then(|range| {
                // The Update delta is minimized FIRST,
                // so the effective spans are what protection validation
                // sees — shared prefix/suffix bytes and lifted interior
                // runs are never checked (they are not written), and
                // EVERY written span must avoid protected content.
                let effective = effective_edit(snapshot, operation, range);
                for span in &effective.spans {
                    check_protection(snapshot, operation, (span.start, span.end))?;
                }
                // The splice-merge refusal runs on the RESOLVED range and
                // the full replacement: it is about the boundary bytes,
                // not the minimized delta.
                check_following_heading_merge(snapshot, operation, range)?;
                Ok(effective)
            });
        match outcome {
            Ok(effective) => {
                resolved.push(ResolvedOperation {
                    operation: index,
                    spans: effective.spans,
                });
                verdicts.push(OpVerdict::pass(index, operation.kind));
            }
            Err(failure) => {
                verdicts.push(OpVerdict::fail(
                    index,
                    operation.kind,
                    failure.reason,
                    failure.suggestion,
                ));
            }
        }
    }
    // Overlap diagnosis runs on the partial resolved set too:
    // a sibling failing an unrelated check must not hide
    // conflicts among otherwise-valid operations — hiding them makes a
    // caller fix one op and rediscover the overlap on a second
    // rejected round-trip.
    mark_overlaps(&resolved, &mut verdicts);
    if verdicts.iter().any(|verdict| !verdict.ok) {
        // A rejected batch never produces a partial resolution set.
        resolved.clear();
    }
    (verdicts, resolved)
}

pub(crate) fn apply_batch_with_rules(
    snapshot: &Snapshot,
    batch: &EditBatch,
    rules: &crate::lint::MarkdownRules,
    mode: crate::conformance::ConformanceWrites,
    display_path: &str,
) -> Result<BatchResult, EditBatchError> {
    if batch.operations.len() > MAX_OPERATIONS {
        return Err(EditBatchError::TooManyOperations {
            actual: batch.operations.len(),
            max: MAX_OPERATIONS,
        });
    }

    let (mut verdicts, resolved) = classify_and_resolve(snapshot, &batch.operations);
    // The ONE check (the mutation-policy seam): a stale token fails every
    // otherwise-valid operation with the seam's reason and its
    // recovery suggestion; operations with their own coordinate failure
    // keep that specific verdict. Either way nothing is applied.
    let precondition = crate::mutation::check(
        &snapshot.version,
        Some(&batch.expected_version),
        &snapshot.recovery_target(),
    );
    if let Err(error) = &precondition
        && !batch.operations.is_empty()
    {
        for verdict in verdicts.iter_mut().filter(|verdict| verdict.ok) {
            *verdict =
                OpVerdict::fail(verdict.op, verdict.kind, error.reason(), error.suggestion());
        }
    }
    if verdicts.iter().any(|verdict| !verdict.ok) {
        return Err(EditBatchError::Rejected { verdicts });
    }
    if let Err(error) = precondition {
        // Empty batch with a stale token: no operation to attribute.
        return Err(EditBatchError::Precondition(error));
    }

    let mut text = snapshot.text.clone();
    // A resolved operation decomposes into disjoint spans; each is a
    // separate bottom-up splice (all ranges resolved against the
    // original bytes). Descending (start, end, operation)
    // order keeps later offsets stable and preserves the pre-multi-span
    // tiebreak semantics.
    let mut bottom_up: Vec<(usize, Span)> = Vec::new();
    for operation in resolved {
        for span in operation.spans {
            bottom_up.push((operation.operation, span));
        }
    }
    bottom_up.sort_by(|left, right| {
        (right.1.start, right.1.end, right.0).cmp(&(left.1.start, left.1.end, left.0))
    });
    for (_, span) in &bottom_up {
        text.replace_range(span.start..span.end, &span.replacement);
    }
    let addressed_spans: Vec<std::ops::Range<usize>> = bottom_up
        .iter()
        .map(|(_, span)| span.start..span.end)
        .collect();
    // The produced-text gate: source parse, fold integrity, the
    // conservation guard, and the markdown delta under the write mode.
    // The delta rides the result as structured warnings; the strict mode
    // refuses instead.
    let new_lint = validate_produced_text(
        snapshot.vault_root.as_deref(),
        snapshot.protection_context(),
        &snapshot.target,
        &snapshot.text,
        &text,
        rules,
        mode,
        &ProducedTextAddressing {
            spans: &addressed_spans,
            titles: &[],
        },
    )
    .map_err(|error| EditBatchError::InvalidOutput(error.to_string()))?;
    // The frontmatter-shape guard: a body operation may not create or
    // remove the target's leading `---` block — that block is the
    // frontmatter operations' surface. The element seam runs the
    // produced-text gate as well, and its frontmatter operations own the
    // block, so the check belongs to this seam. It runs after that gate,
    // so an unparseable payload keeps its parse refusal.
    validate_frontmatter_shape(&snapshot.text, &text).map_err(EditBatchError::InvalidOutput)?;
    let warnings = new_lint
        .iter()
        .map(|finding| crate::warning::Warning::from_finding(finding, display_path))
        .collect();

    Ok(BatchResult {
        version: version_for(&text),
        changed: text != snapshot.text,
        text,
        operation_count: batch.operations.len(),
        kinds: batch
            .operations
            .iter()
            .map(|operation| operation.kind)
            .collect(),
        ops: verdicts,
        history_entry: None,
        warnings,
        addressed_spans,
        target_kind: snapshot.kind(),
    })
}

/// Apply and persist a batch through the target's existing write seam.
///
/// The target is locked before its current bytes are read, then the version
/// check, transformation, effective schema validation, and atomic replacement
/// run in one critical section. Imported docs and live issues are prepared in
/// memory so no post-write bookkeeping can leave a partially applied batch.
/// Plain Markdown stays schema-free and has no synthetic history section.
/// Doc types with `doc_sections.history: false` keep that policy: they return
/// `history_entry: None` rather than receiving an out-of-band history entry.
/// Archived issues are persisted per the materialize/in-place policy
/// (body edits materialize through the hybrid-hydration path gated on
/// `archive.hydrate_statuses`; record-level mutations append delta lines
/// or a corrected snapshot in place — see the module documentation).
///
/// # Errors
///
/// Returns [`EditBatchError`] for stale snapshots, invalid batches, source
/// validation failures, unsafe paths, or persistence errors.
pub fn apply_batch_to_target(
    vault: &Vault,
    snapshot: &Snapshot,
    batch: &EditBatch,
) -> Result<BatchResult, EditBatchError> {
    // Archived issues build their snapshot from the record (markdown), so
    // the canonical-file re-read below cannot apply. Route the whole
    // critical section through the archived persist path with the
    // by-id lock.
    if snapshot.kind() == TargetKind::ArchivedIssue {
        return apply_batch_to_archived(vault, snapshot, batch);
    }
    let (safe_target, path) = canonical_target(vault, &snapshot.target)
        .map_err(|error| EditBatchError::Snapshot(error.to_string()))?;
    let _lock = lock_target(vault, &safe_target)
        .map_err(|error| EditBatchError::Persist(error.to_string()))?;
    let text =
        fs::read_to_string(&path).map_err(|error| EditBatchError::Snapshot(error.to_string()))?;
    validate_source(Some(&vault.root), &safe_target, &text)
        .map_err(|error| EditBatchError::Snapshot(error.to_string()))?;
    // Re-derive the context under the lock: the version check guards the
    // bytes, not the register, and a protection answer must come from the
    // configuration that governs this write.
    let context = safe_target.protection_context(vault);
    let protected_ranges = crate::target::protected_ranges_in(vault, &safe_target, context, &text)
        .map_err(|error| EditBatchError::Snapshot(error.to_string()))?;
    let frontmatter_classes = frontmatter_classes_for(vault, &safe_target, &text)
        .map_err(|error| EditBatchError::Snapshot(error.to_string()))?;
    let named_type = crate::doc::named_type_at(
        vault,
        safe_target.path(),
        frontmatter_str(&text, "type").as_deref(),
    );
    let current = Snapshot::build(
        safe_target,
        context,
        &text,
        protected_ranges,
        frontmatter_classes,
        named_type,
        Some(vault.root.clone()),
    )
    .map_err(|error| EditBatchError::Snapshot(error.to_string()))?;
    let recovery_target = snapshot.recovery_target();
    // The lock-held re-check is the guard form of the one check: the
    // caller's snapshot token against the bytes that won the lock.
    crate::mutation::check(&current.version, Some(&snapshot.version), &recovery_target)
        .map_err(EditBatchError::Precondition)?;
    let rules = crate::lint::vault_markdown_rules(vault);
    let mode = vault
        .conformance_writes_mode()
        .map_err(|error| EditBatchError::Persist(error.to_string()))?;
    let display_path = crate::graph::vault_relative_path(vault, current.path());
    let mut result = apply_batch_with_rules(&current, batch, &rules, mode, &display_path)?;
    if !result.changed {
        return Ok(result);
    }
    let finalised = finalise_batch_artifact(vault, &current, &result, &rules, mode, &display_path)?;
    write_checked(
        current.path(),
        current.text(),
        &finalised.text,
        &current.version,
        &recovery_target,
    )?;
    result.text = finalised.text;
    result.warnings = finalised.warnings;
    result.history_entry = finalised.history_entry;
    result.version = version_for(&result.text);
    Ok(result)
}

/// The finalised in-memory artifact of one changed batch: the bytes
/// persistence writes, the artifact delta warnings they carry, and the
/// canonical history action the write records.
pub(crate) struct FinalisedArtifact {
    /// The post-preparation bytes a write persists.
    pub(crate) text: String,
    /// The artifact delta warnings of those bytes under the write mode.
    pub(crate) warnings: Vec<crate::warning::Warning>,
    /// The canonical history action the write records, when one applies.
    pub(crate) history_entry: Option<String>,
}

/// Finalise one changed batch on a non-archived snapshot without
/// persisting it: plain and registered targets take the single-trailing-
/// newline byte discipline; a managed docs-tree doc runs the canonical
/// `prepare_doc_text`; a live issue records its batch edit entry and
/// re-renders the record. The artifact gate then runs on the finalised
/// bytes, so the payload describes the artifact a write would persist.
///
/// # Errors
///
/// Returns [`EditBatchError::Persist`] for preparation/parse failures and
/// [`EditBatchError::InvalidOutput`] when the artifact gate refuses the
/// finalised bytes.
pub(crate) fn finalise_batch_artifact(
    vault: &Vault,
    snapshot: &Snapshot,
    result: &BatchResult,
    rules: &crate::lint::MarkdownRules,
    mode: crate::conformance::ConformanceWrites,
    display_path: &str,
) -> Result<FinalisedArtifact, EditBatchError> {
    let managed_doc = snapshot.kind() == TargetKind::ImportedDoc
        && snapshot.protection_context().owns_managed_sections();
    let prepared = match snapshot.kind() {
        // A registered doc is repository-authored: it owns no managed
        // tail and no frontmatter, so the canonical doc preparation
        // (unfold/refold, heading renumbering, the auto TOC and the auto
        // History entry) must not run. It shares the plain byte
        // discipline with plain Markdown: the produced bytes, one
        // trailing newline.
        TargetKind::PlainMarkdown => crate::doc::ensure_single_trailing_newline(&result.text),
        TargetKind::ImportedDoc if !managed_doc => {
            crate::doc::ensure_single_trailing_newline(&result.text)
        }
        TargetKind::ImportedDoc => {
            let written =
                crate::doc::prepare_doc_text(vault, snapshot.path(), snapshot.text(), &result.text)
                    .map_err(|error| EditBatchError::Persist(error.to_string()))?;
            written.doc.to_markdown()
        }
        TargetKind::LiveIssue => {
            let mut parsed = crate::issue::parse_issue(
                &crate::graph::vault_relative_path(vault, snapshot.path()),
                &result.text,
            )
            .map_err(|error| EditBatchError::Persist(error.to_string()))?;
            let action = format!("batch edit: {} operation(s)", result.operation_count);
            parsed.record_change(&crate::issue::now_rfc3339(), &action);
            let rendered = crate::issue::render_issue(&parsed);
            let warnings = final_artifact_warnings(
                vault,
                &snapshot.target,
                snapshot.text(),
                &rendered,
                rules,
                mode,
                &result.addressed_spans,
                display_path,
            )?;
            return Ok(FinalisedArtifact {
                text: rendered,
                warnings,
                history_entry: Some(action),
            });
        }
        TargetKind::ArchivedIssue => {
            return Err(EditBatchError::Snapshot(
                "archived targets route through the archived critical section".to_string(),
            ));
        }
    };
    let warnings = final_artifact_warnings(
        vault,
        &snapshot.target,
        snapshot.text(),
        &prepared,
        rules,
        mode,
        &result.addressed_spans,
        display_path,
    )?;
    let history_entry = if managed_doc {
        history_entry_for_doc(snapshot.text(), &prepared)
    } else {
        None
    };
    Ok(FinalisedArtifact {
        text: prepared,
        warnings,
        history_entry,
    })
}

/// The result of persisting a batch edit to an archived issue.
#[derive(Clone, Copy)]
pub(crate) enum ArchivedPersist {
    /// The record was mutated in place (delta line(s) appended; a change
    /// outside the delta vocabulary re-snapshots).
    Reappended,
    /// The record materialized to a markdown file (hybrid hydration).
    Materialized,
}

/// The archived-issue critical section of [`apply_batch_to_target`].
///
/// The target lock is a canonical path lock over the archive log — every
/// archived-id edit for one log serializes (the same shape as the other
/// target kinds). The current record is re-read from the archive inside
/// the lock (last-line-wins), the batch version is checked against the
/// record's rendered markdown, the pure batch transform runs, and the
/// result persists per [`persist_archived_batch`].
fn apply_batch_to_archived(
    vault: &Vault,
    snapshot: &Snapshot,
    batch: &EditBatch,
) -> Result<BatchResult, EditBatchError> {
    let Target::ArchivedIssue { id, archive_path } = &snapshot.target else {
        return Err(EditBatchError::Snapshot(
            "internal: archived application requires an archived target".to_string(),
        ));
    };
    let _lock = lock_target(vault, &snapshot.target)
        .map_err(|error| EditBatchError::Persist(error.to_string()))?;
    // Re-read the effective record inside the lock; the snapshot was
    // rendered from this store, so the bytes must match the version.
    let record = crate::archive::read_archived(vault, id)
        .map_err(|error| EditBatchError::Snapshot(error.to_string()))?
        .ok_or_else(|| {
            EditBatchError::Snapshot(format!("archived issue {id} not found in the archive"))
        })?;
    let markdown = crate::issue::render_issue(&record);
    let safe_target = Target::ArchivedIssue {
        id: id.clone(),
        archive_path: archive_path.clone(),
    };
    let current = Snapshot::from_text(safe_target, &markdown)
        .map_err(|error| EditBatchError::Snapshot(error.to_string()))?;
    // The lock-held re-check is the guard form of the one check.
    crate::mutation::check(
        &current.version,
        Some(&snapshot.version),
        &snapshot.recovery_target(),
    )
    .map_err(EditBatchError::Precondition)?;
    let rules = crate::lint::vault_markdown_rules(vault);
    let mode = vault
        .conformance_writes_mode()
        .map_err(|error| EditBatchError::Persist(error.to_string()))?;
    let display_path = crate::graph::vault_relative_path(vault, current.path());
    let mut result = apply_batch_with_rules(&current, batch, &rules, mode, &display_path)?;
    if !result.changed {
        return Ok(result);
    }
    // The payload must describe the artifact the store
    // holds, not the pre-persist batch output. The artifact is the
    // render of the corrected record — the materialized markdown file
    // and the appended JSONL record lines (whose effective markdown is the
    // same render) carry identical bytes — while the batch output's own
    // normalization (the parser's body trim) is not. Derive the
    // corrected record first, then run the artifact pass on its render.
    let finalised = finalise_archived_artifact(
        vault,
        &current,
        &record,
        &result,
        &rules,
        mode,
        &display_path,
    )?;
    result.text = finalised.artifact.text;
    result.warnings = finalised.artifact.warnings;
    result.history_entry = finalised.artifact.history_entry;
    result.version = version_for(&result.text);
    persist_archived_batch(vault, &finalised.corrected, finalised.route)?;
    Ok(result)
}

/// The finalised artifact of one changed archived-issue batch: the
/// corrected record and its persistence route, plus the shared finalised
/// payload.
pub(crate) struct FinalisedArchivedArtifact {
    /// The corrected record the archive store holds after the write.
    pub(crate) corrected: crate::issue::Issue,
    /// The persistence route the corrected record's body change implies.
    pub(crate) route: ArchivedPersist,
    /// The finalised payload fields: the record's render and its delta
    /// warnings under the write mode.
    pub(crate) artifact: FinalisedArtifact,
}

/// Finalise one changed archived-issue batch without persisting it: parse
/// the batch output into the corrected record (carrying the stored slug),
/// record its batch-history action, render the record, and run the
/// artifact gate on that render.
///
/// # Errors
///
/// Returns [`EditBatchError::Persist`] when the edited render cannot be
/// parsed into the record and [`EditBatchError::InvalidOutput`] when the
/// artifact gate refuses the render.
pub(crate) fn finalise_archived_artifact(
    vault: &Vault,
    snapshot: &Snapshot,
    before_record: &crate::issue::Issue,
    result: &BatchResult,
    rules: &crate::lint::MarkdownRules,
    mode: crate::conformance::ConformanceWrites,
    display_path: &str,
) -> Result<FinalisedArchivedArtifact, EditBatchError> {
    let action = format!("batch edit: {} operation(s)", result.operation_count);
    let (corrected, route) =
        corrected_archived_record(vault, before_record, snapshot, result, &action)?;
    let rendered = crate::issue::render_issue(&corrected);
    let warnings = final_artifact_warnings(
        vault,
        &snapshot.target,
        snapshot.text(),
        &rendered,
        rules,
        mode,
        &result.addressed_spans,
        display_path,
    )?;
    Ok(FinalisedArchivedArtifact {
        corrected,
        route,
        artifact: FinalisedArtifact {
            text: rendered,
            warnings,
            history_entry: Some(action),
        },
    })
}

/// Derive the corrected record for an archived batch edit from the batch
/// output, plus the persistence route its body change implies.
///
/// The record is parsed from the edited render, the stored slug is
/// carried over (the rendered markdown never carries it), the body
/// change is detected against the pre-edit render, and the batch audit
/// entry is appended — so the caller can render the corrected record and
/// describe it in the payload before anything is persisted.
fn corrected_archived_record(
    vault: &Vault,
    before_record: &crate::issue::Issue,
    current: &Snapshot,
    result: &BatchResult,
    action: &str,
) -> Result<(crate::issue::Issue, ArchivedPersist), EditBatchError> {
    // `slug` is a struct/filename field the rendered
    // markdown never carries (the archive-path identity yields ""), so
    // carry it from the effective pre-edit record — hydrate-on-edit and
    // the in-place re-append must never de-name the record. Every other
    // struct field round-trips through the render (including the `extra`
    // passthrough and `linked_commits`), so slug is the only carry-over.
    let mut record = crate::issue::parse_issue(
        &crate::graph::vault_relative_path(vault, current.path()),
        &result.text,
    )
    .map_err(|error| EditBatchError::Persist(error.to_string()))?;
    record.slug.clone_from(&before_record.slug);
    // The pre-edit body for change detection (the snapshot's markdown).
    let before_body = crate::issue::parse_issue(
        &crate::graph::vault_relative_path(vault, current.path()),
        current.text(),
    )
    .map_or_default(|parsed| parsed.body);
    let route = if record.body == before_body {
        ArchivedPersist::Reappended
    } else {
        ArchivedPersist::Materialized
    };
    record.record_change(&crate::issue::now_rfc3339(), action);
    Ok((record, route))
}

/// Persist an already-corrected archived record per the route its body
/// change implies.
///
/// Persistence policy:
///
/// - **Body edits** (any operation whose resolved range touches the
///   record's `body` — the live issue's `## Description` section)
///   materialize through [`crate::issue::materialize_issue_locked`]
///   (hybrid hydration): the edited issue is by definition active again
///   (it has a file), the archive record is shadowed (markdown wins on
///   read), and the write is atomic. Materialization is gated on
///   `archive.hydrate_statuses` — a status not in the list rejects the
///   edit loudly before anything is written, exactly like the
///   standalone `materialize_issue` path.
/// - **Record-level mutations** (comments/subtasks/metadata — every
///   operation that does not touch the body) mutate the effective
///   record in place: append the delta lines for the change against the
///   effective record through the validated-temp-plus-rename archive
///   writer, falling back to a corrected snapshot when the change lies
///   outside the delta vocabulary. The log is append-only, last-line-wins;
///   no markdown file appears.
///
/// The caller ([`apply_batch_to_archived`]) derived and rendered the
/// corrected record before this call, so the payload it returns holds
/// the artifact's own text and version; this function only materializes
/// or appends the record's lines. Both routes keep the batch in the JSONL
/// log; only the persistence mechanics differ.
///
/// Writes go through the per-issue lock (a canonical path lock) with
/// [`crate::issue::materialize_issue_locked`], so the critical section is
/// the same shape as every other target kind.
///
/// # Errors
///
/// [`EditBatchError::Persist`] for archive/markdown write failures and
/// hydration-policy refusals.
fn persist_archived_batch(
    vault: &Vault,
    corrected: &crate::issue::Issue,
    route: ArchivedPersist,
) -> Result<(), EditBatchError> {
    match route {
        // A body edit makes the issue active again: the new markdown file
        // shadows the archived record (markdown wins on read). The
        // caller already holds the per-issue lock, so the locked variant
        // is mandatory — a nested acquire would deadlock.
        ArchivedPersist::Materialized => {
            crate::issue::materialize_issue_locked(vault, corrected)
                .map_err(|error| EditBatchError::Persist(error.to_string()))?;
        }
        // Record-level metadata/comment/subtask mutation: append the
        // delta lines for the change in place (append-only, last-line-wins),
        // re-snapshotting when the change lies outside the delta vocabulary.
        // The record carries its own audit entry, mirroring the direct-JSON
        // helpers (archive_comment_add / archive_subtask_set). The
        // caller already holds the per-archive-path flock, so the locked
        // variant is mandatory — a nested acquire would deadlock on the
        // same lock file.
        ArchivedPersist::Reappended => {
            crate::archive::write_archived_locked(vault, corrected)
                .map_err(|error| EditBatchError::Persist(error.to_string()))?;
        }
    }
    Ok(())
}

#[derive(Debug)]
/// One resolved operation: the operation's index plus the disjoint
/// spans actually written (an Update may contribute several;
/// other kinds exactly one). All ranges resolve against the original
/// snapshot coordinates.
struct ResolvedOperation {
    operation: usize,
    spans: Vec<Span>,
}

/// One per-operation validation failure: what went wrong and how to
/// recover (the two halves of an [`OpVerdict`] failure).
struct OpFailure {
    reason: String,
    suggestion: String,
}

/// The protected-content recovery suggestion shared by every protection
/// hit.
const PROTECTED_SUGGESTION: &str = "move the operation outside managed content — History/Comments sections and managed frontmatter fields are never editable; the numbered read flags protected lines";

/// The comments-span door clause appended to a protected-range suggestion
/// when the refused range intersects the `## Comments` span: the span's
/// content is written through the `comments` tool alone.
const COMMENTS_DOOR_CLAUSE: &str = "comment content is written through the comments tool alone: op update replaces a comment body (fetch it first with op show)";

/// The recovery pointer for a section selector that names or resolves
/// into the managed `## Comments` span.
const SPAN_DOOR_SUGGESTION: &str = "write the comment through the comments tool — op update replaces a comment body (fetch it first with op show)";

/// The overlap recovery suggestion.
const OVERLAP_SUGGESTION: &str = "merge the overlapping operations or adjust their ranges; every range resolves against the original snapshot coordinates";

fn check_payload(edit: &EditOperation) -> Result<(), OpFailure> {
    if edit.text.len() > MAX_OPERATION_BYTES {
        return Err(OpFailure {
            reason: format!(
                "payload is {} bytes; maximum is {MAX_OPERATION_BYTES}",
                edit.text.len()
            ),
            suggestion: "shorten the payload or split it across several operations".to_string(),
        });
    }
    let longest = edit
        .text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).len())
        .max()
        .unwrap_or(0);
    if longest > MAX_LINE_BYTES {
        return Err(OpFailure {
            reason: format!("logical line payload is {longest} bytes; maximum is {MAX_LINE_BYTES}"),
            suggestion: "wrap the payload into shorter lines".to_string(),
        });
    }
    Ok(())
}

/// Validate that the (effective) range of `edit` touches no managed
/// protected content. The caller minimizes Update deltas first,
/// so this sees the inner range actually written.
fn check_protection(
    snapshot: &Snapshot,
    edit: &EditOperation,
    range: (usize, usize),
) -> Result<(), OpFailure> {
    if let Some(protected) = snapshot.protected_ranges.iter().find(|protected| {
        protected.overlaps(range.0, range.1)
            || (edit.kind == EditKind::Insert
                && range.0 == snapshot.text.len()
                && protected.end == snapshot.text.len())
    }) {
        // A refusal that intersects the `## Comments` span gains the span
        // door clause; the generic wording stays for History and
        // frontmatter hits.
        let span_hit = crate::comment::comments_span(snapshot.text())
            .is_some_and(|(span_start, span_end)| range.0 < span_end && span_start < range.1);
        let suggestion = if span_hit {
            format!("{PROTECTED_SUGGESTION}; {COMMENTS_DOOR_CLAUSE}")
        } else {
            PROTECTED_SUGGESTION.to_string()
        };
        return Err(OpFailure {
            reason: format!(
                "overlaps protected range {}..{} ({:?})",
                protected.start, protected.end, protected.kind
            ),
            suggestion,
        });
    }
    Ok(())
}

/// Refuse the splice payload that would demote the following heading:
/// when the resolved range ends exactly at a heading line's start and
/// the operation's replacement does not end with a line terminator, the
/// splice glues that heading onto the payload's last line — the heading
/// stops being a heading, the section disappears from the read map, and
/// no lint finding reports it (a demoted heading is not a heading). The
/// payload must re-supply the range's trailing separator (the blank
/// line the range carried), or the caller addresses the region so the
/// separator stays inside the range. A replacement ending with a
/// terminator is untouched, a range ending at EOF has no following
/// line, and a range followed by non-heading content keeps its existing
/// behavior (the `replace` line-structure advisory).
fn check_following_heading_merge(
    snapshot: &Snapshot,
    edit: &EditOperation,
    range: (usize, usize),
) -> Result<(), OpFailure> {
    let (start, end) = range;
    if end >= snapshot.text.len() {
        return Ok(());
    }
    let Some(heading) = snapshot
        .sections()
        .iter()
        .find(|section| section.start == end)
    else {
        return Ok(());
    };
    let replacement = replacement_text(snapshot, edit, start, end);
    if replacement.is_empty() || replacement.ends_with(['\n', '\r']) {
        return Ok(());
    }
    let title = heading.path.last().map_or("", String::as_str);
    Err(OpFailure {
        reason: format!(
            "payload merges the following heading {title:?} into its last line: the \
             selected range's trailing separator is not re-supplied and the heading \
             would stop being a heading"
        ),
        suggestion: "include the separator in the payload — end it with the blank line \
                     that keeps the following heading separate — or use section \
                     addressing that keeps the separator with its section"
            .to_string(),
    })
}

fn resolve_target(snapshot: &Snapshot, edit: &EditOperation) -> Result<(usize, usize), OpFailure> {
    match &edit.target {
        EditTarget::Lines { start, end } => {
            let line_count = snapshot.lines.len();
            if *start == 0 || *end < *start {
                return Err(OpFailure {
                    reason: "line ranges are 1-based and require start <= end".to_string(),
                    suggestion: "use a 1-based inclusive line range with start <= end".to_string(),
                });
            }
            if edit.kind == EditKind::Insert {
                if start != end || *start > line_count.saturating_add(1) {
                    return Err(OpFailure {
                        reason: "insert line targets must be one cursor line from 1 through line_count + 1".to_string(),
                        suggestion: format!(
                            "read the target first and use one cursor line within 1..={}",
                            line_count.saturating_add(1)
                        ),
                    });
                }
                let position = snapshot
                    .lines
                    .get(start.saturating_sub(1))
                    .map_or(snapshot.text.len(), |line| line.start);
                return Ok((position, position));
            }
            if *end > line_count || line_count == 0 {
                return Err(OpFailure {
                    reason: format!("line range {start}..{end} is outside 1..={line_count}"),
                    suggestion: format!(
                        "read the target first and use lines within 1..={line_count}"
                    ),
                });
            }
            let first = &snapshot.lines[start - 1];
            let last = &snapshot.lines[end - 1];
            Ok((first.start, last.end))
        }
        EditTarget::Bytes { start, end } => {
            if *start > *end || *end > snapshot.text.len() {
                return Err(OpFailure {
                    reason: format!(
                        "byte range {start}..{end} is outside 0..={}",
                        snapshot.text.len()
                    ),
                    suggestion: format!(
                        "byte targets are half-open 0-based offsets within 0..={}; the numbered read's lines are byte-exact",
                        snapshot.text.len()
                    ),
                });
            }
            if !snapshot.text.is_char_boundary(*start) || !snapshot.text.is_char_boundary(*end) {
                return Err(OpFailure {
                    reason: "byte range must start and end on UTF-8 character boundaries"
                        .to_string(),
                    suggestion:
                        "align both offsets to character boundaries; the numbered read's lines are byte-exact"
                            .to_string(),
                });
            }
            if edit.kind == EditKind::Insert && start != end {
                return Err(OpFailure {
                    reason: "insert byte targets must be zero-width".to_string(),
                    suggestion: "set start == end at the insertion offset".to_string(),
                });
            }
            Ok((*start, *end))
        }
        EditTarget::Section { path } => {
            if path.is_empty() {
                return Err(OpFailure {
                    reason: "section selector cannot be empty".to_string(),
                    suggestion: "name at least the root heading".to_string(),
                });
            }
            // A path naming or resolving into the managed `## Comments`
            // span is refused at the boundary with the span door — the
            // span is a tool-owned thread, not part of the document
            // section model, and its heading is a write target only in
            // the write-sense (it is still the span). Target kinds that
            // own no managed span (plain Markdown) skip the door.
            let path_refs: Vec<&str> = path.iter().map(String::as_str).collect();
            if let Some(message) = crate::edit_ops::span_write_refusal(
                snapshot.text(),
                &path_refs,
                crate::edit_ops::SpanOwnership::for_context(snapshot.protection_context()),
            ) {
                return Err(OpFailure {
                    reason: message,
                    suggestion: SPAN_DOOR_SUGGESTION.to_string(),
                });
            }
            let Some((start, end)) = snapshot.section_range(path) else {
                return Err(OpFailure {
                    reason: format!("section selector {path:?} matched no heading"),
                    suggestion: closest_section_suggestion(snapshot, path),
                });
            };
            if edit.kind == EditKind::Insert {
                Ok((start, start))
            } else {
                Ok((start, end))
            }
        }
    }
}

/// The recovery pointer for a section selector that matched no heading:
/// the first document-order section whose path contains the requested
/// leaf title case-insensitively, or a generic read-first hint.
fn closest_section_suggestion(snapshot: &Snapshot, path: &[String]) -> String {
    let generic =
        "match a heading title exactly; the numbered read lists each line's deepest section"
            .to_string();
    let Some(leaf) = path.last() else {
        return generic;
    };
    let leaf = leaf.to_lowercase();
    snapshot
        .sections()
        .iter()
        .map(|section| section.path.join("/"))
        .find(|candidate| candidate.to_lowercase().contains(&leaf))
        .map_or(generic, |closest| {
            format!(
                "no heading matched; the closest section path is \"{closest}\" — copy section paths from the numbered read's section field"
            )
        })
}

/// Mark every member of every conflicting pair as failed, naming ALL of
/// each operation's overlapping peers — fixing one peer must not
/// rediscover a second hidden conflict on retry. Verdict order is
/// untouched. Pairwise comparison keeps
/// the exact [`ranges_overlap`] semantics for spanning, adjacent, and
/// zero-width pairs alike, and [`MAX_OPERATIONS`] bounds the cost.
///
/// Detection runs on the EFFECTIVE spans: a minimized Update
/// conflicts only where its written spans land — an
/// edit that collapsed to zero written bytes (an all-empty span list or
/// all-zero-width-empty spans) takes no part in conflict marking at all.
fn mark_overlaps(resolved: &[ResolvedOperation], verdicts: &mut [OpVerdict]) {
    let mut peers: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); verdicts.len()];
    for (left_index, left) in resolved.iter().enumerate() {
        if writes_no_bytes(left) {
            continue;
        }
        for right in resolved.iter().skip(left_index + 1) {
            if writes_no_bytes(right) {
                continue;
            }
            let conflicts = left.spans.iter().any(|left_span| {
                !span_writes_no_bytes(left_span)
                    && right.spans.iter().any(|right_span| {
                        !span_writes_no_bytes(right_span)
                            && ranges_overlap(
                                left_span.start,
                                left_span.end,
                                right_span.start,
                                right_span.end,
                            )
                    })
            });
            if conflicts {
                peers[left.operation].insert(right.operation);
                peers[right.operation].insert(left.operation);
            }
        }
    }
    for (mine, others) in peers.into_iter().enumerate() {
        if others.is_empty() {
            continue;
        }
        let named = others
            .into_iter()
            .map(|operation| format!("operation {operation}"))
            .collect::<Vec<_>>()
            .join(" and ");
        verdicts[mine] = OpVerdict::fail(
            mine,
            verdicts[mine].kind,
            format!("overlaps {named}"),
            OVERLAP_SUGGESTION,
        );
    }
}

fn replacement_text(snapshot: &Snapshot, edit: &EditOperation, start: usize, end: usize) -> String {
    if edit.kind == EditKind::Delete {
        return String::new();
    }
    if !matches!(edit.target, EditTarget::Lines { .. }) {
        return edit.text.clone();
    }
    let preserve_termination = edit.kind == EditKind::Update
        && end > start
        && snapshot.text.as_bytes().get(end - 1) == Some(&b'\n')
        && edit.kind != EditKind::Insert;
    let newline = if snapshot.text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut text = edit.text.clone();
    if edit.kind == EditKind::Insert {
        if start > 0 && !snapshot.text[..start].ends_with(['\n', '\r']) && !text.is_empty() {
            text.insert_str(0, newline);
        }
        if !text.is_empty() && !text.ends_with(['\n', '\r']) {
            text.push_str(newline);
        }
    } else if edit.kind == EditKind::Update && preserve_termination {
        if !text.ends_with(['\n', '\r']) {
            text.push_str(newline);
        }
    } else if edit.kind == EditKind::Update && text.ends_with(['\n', '\r']) {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    text
}

/// The effective form of one resolved operation:
/// the byte ranges actually written plus their replacements. An
/// [`EditKind::Update`] decomposes into several disjoint spans (the
/// interior unchanged runs are lifted, never written); every other kind
/// is a single byte-exact span.
#[derive(Debug)]
struct EffectiveEdit {
    spans: Vec<Span>,
}

/// One written span of a resolved operation: a byte range in the ORIGINAL
/// snapshot plus the replacement text for it (the `Op` cell).
#[derive(Debug)]
struct Span {
    start: usize,
    end: usize,
    replacement: String,
}

/// The interior-size bound of the multi-span delta. The
/// Myers/LCS decomposition is O(k²) worst case in the interior's
/// character count; the common prefix/suffix are stripped first, and an
/// interior larger than this bound falls back to the single contiguous
/// inner delta (the documented bounded analogue) so a pathological
/// full-range rewrite never pays a quadratic diff. Real deltas (Copy-
/// as-Decode's measured spans: mean 126 tokens, p95 537, §4.2 Table 2)
/// are far below this.
const MULTI_SPAN_MAX_INTERIOR_CHARS: usize = 4096;

/// Compute the effective edit of one operation over its resolved range.
///
/// For [`EditKind::Update`] the computed replacement is minimized
/// against the selected text: the longest common character prefix and
/// suffix are lifted out, then the remaining interior is decomposed
/// into a MULTI-SPAN delta: every unchanged interior run is
/// lifted as its own gap (Copy-as-Decode's `Op*` economy,
/// arXiv:2604.18170v1 §2.1), so only the genuinely changed byte ranges
/// are written. Identical input collapses to an empty span list (a
/// zero-byte no-op); a pure suffix or prefix edit collapses to a
/// zero-width insertion; an interior exceeding
/// [`MULTI_SPAN_MAX_INTERIOR_CHARS`] falls back to the single
/// contiguous inner delta. Every other kind applies over the resolved
/// range unchanged — [`EditKind::Replace`] stays byte-exact by
/// contract, and Insert/Delete have no delta to shrink.
///
/// The comparison walks characters, not bytes, so trimming never splits
/// a multi-byte character even when two distinct characters share a
/// UTF-8 lead byte (`é` vs `ê`).
fn effective_edit(
    snapshot: &Snapshot,
    edit: &EditOperation,
    range: (usize, usize),
) -> EffectiveEdit {
    let (start, end) = range;
    let replacement = replacement_text(snapshot, edit, start, end);
    if edit.kind != EditKind::Update {
        return EffectiveEdit {
            spans: vec![Span {
                start,
                end,
                replacement,
            }],
        };
    }
    let original = &snapshot.text[start..end];
    // Byte offset after the common character prefix (identical in both
    // strings, so one offset serves both).
    let prefix: usize = original
        .chars()
        .zip(replacement.chars())
        .take_while(|(original_char, replacement_char)| original_char == replacement_char)
        .map(|(original_char, _)| original_char.len_utf8())
        .sum();
    let rest_original = &original[prefix..];
    let rest_replacement = &replacement[prefix..];
    // Byte length of the common character suffix over the remainders —
    // bounded by the shorter remainder, so prefix and suffix never
    // double-count the same bytes.
    let suffix: usize = rest_original
        .chars()
        .rev()
        .zip(rest_replacement.chars().rev())
        .take_while(|(original_char, replacement_char)| original_char == replacement_char)
        .map(|(original_char, _)| original_char.len_utf8())
        .sum();
    let inner_original = &rest_original[..rest_original.len() - suffix];
    let inner_replacement = &rest_replacement[..rest_replacement.len() - suffix];
    let shift = start + prefix;

    if inner_original.is_empty() && inner_replacement.is_empty() {
        // A fully collapsed no-op: nothing is written.
        return EffectiveEdit { spans: Vec::new() };
    }
    if inner_original.is_empty() {
        // A pure suffix insertion collapses to a zero-width insertion.
        return EffectiveEdit {
            spans: vec![Span {
                start: shift,
                end: shift,
                replacement: inner_replacement.to_string(),
            }],
        };
    }
    if inner_replacement.is_empty() {
        // A pure prefix deletion collapses to a zero-width-range delete.
        return EffectiveEdit {
            spans: vec![Span {
                start: shift,
                end: shift + inner_original.len(),
                replacement: String::new(),
            }],
        };
    }
    // Both interiors non-empty: the multi-span decomposition (bounded).
    if let Some(spans) = multispan_delta(inner_original, inner_replacement, shift) {
        return EffectiveEdit { spans };
    }
    // Over-cap fallback: the single contiguous inner delta (the
    // bounded analogue).
    EffectiveEdit {
        spans: vec![Span {
            start: shift,
            end: shift + inner_original.len(),
            replacement: inner_replacement.to_string(),
        }],
    }
}

/// The character-index → byte-offset table of a string (length n+1, the
/// last entry is the string's byte length) — used to translate `similar`
/// diff-op character ranges into the original/replacement byte ranges.
#[must_use]
fn char_byte_offsets(s: &str) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(s.chars().count() + 1);
    let mut byte = 0usize;
    offsets.push(0);
    for character in s.chars() {
        byte += character.len_utf8();
        offsets.push(byte);
    }
    offsets
}

/// The multi-span decomposition of the interior of an
/// Update: character-level Myers over `original` vs `new`, emitting one
/// span per changed (`Delete`/`Insert`/`Replace`) op and skipping
/// `Equal` runs (the interior unchanged economy). `shift` is the byte
/// offset of `original` within the snapshot.
///
/// Returns `None` when either interior exceeds
/// [`MULTI_SPAN_MAX_INTERIOR_CHARS`] (the caller falls back to the
/// single contiguous span), keeping the worst case bounded and
/// deterministic.
#[must_use]
fn multispan_delta(original: &str, new: &str, shift: usize) -> Option<Vec<Span>> {
    let original_chars: Vec<char> = original.chars().collect();
    let new_chars: Vec<char> = new.chars().collect();
    if original_chars.len() > MULTI_SPAN_MAX_INTERIOR_CHARS
        || new_chars.len() > MULTI_SPAN_MAX_INTERIOR_CHARS
    {
        return None;
    }
    // No shared character at all → the LCS is empty and the minimal
    // form is one replacing span; avoid running Myers on a fully-
    // distinct interior (its worst case is the cost of the rewrite
    // itself).
    {
        let (small, large) = if original_chars.len() < new_chars.len() {
            (&original_chars, &new_chars)
        } else {
            (&new_chars, &original_chars)
        };
        let present: std::collections::HashSet<char> = small.iter().copied().collect();
        if !large.iter().any(|character| present.contains(character)) {
            return Some(vec![Span {
                start: shift,
                end: shift + original.len(),
                replacement: new.to_string(),
            }]);
        }
    }
    let diff = similar::TextDiff::from_chars(original, new);
    let original_offsets = char_byte_offsets(original);
    let new_offsets = char_byte_offsets(new);
    let mut spans = Vec::new();
    for op in diff.ops() {
        match *op {
            similar::DiffOp::Equal { .. } => {}
            similar::DiffOp::Delete {
                old_index, old_len, ..
            } => spans.push(Span {
                start: shift + original_offsets[old_index],
                end: shift + original_offsets[old_index + old_len],
                replacement: String::new(),
            }),
            similar::DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => {
                let start = shift + original_offsets[old_index];
                spans.push(Span {
                    start,
                    end: start,
                    replacement: new[new_offsets[new_index]..new_offsets[new_index + new_len]]
                        .to_string(),
                });
            }
            similar::DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => spans.push(Span {
                start: shift + original_offsets[old_index],
                end: shift + original_offsets[old_index + old_len],
                replacement: new[new_offsets[new_index]..new_offsets[new_index + new_len]]
                    .to_string(),
            }),
        }
    }
    Some(spans)
}

/// Whether an effective edit writes zero bytes: a fully collapsed
/// Update no-op. It contributes nothing to the composed
/// text, so it cannot conflict with any sibling.
const fn span_writes_no_bytes(span: &Span) -> bool {
    span.start == span.end && span.replacement.is_empty()
}

fn writes_no_bytes(resolved: &ResolvedOperation) -> bool {
    resolved.spans.iter().all(span_writes_no_bytes)
}

const fn ranges_overlap(
    left_start: usize,
    left_end: usize,
    right_start: usize,
    right_end: usize,
) -> bool {
    if left_start == left_end && right_start == right_end {
        left_start == right_start
    } else if left_start == left_end {
        right_start < left_start && left_start < right_end
    } else if right_start == right_end {
        left_start < right_start && right_start < left_end
    } else {
        left_start < right_end && right_start < left_end
    }
}

fn validate_source(
    vault_root: Option<&Path>,
    target: &Target,
    text: &str,
) -> Result<(), SnapshotError> {
    match target.kind() {
        TargetKind::ImportedDoc | TargetKind::PlainMarkdown => {
            Document::parse(text).map_err(|error| SnapshotError::Source(error.to_string()))?;
        }
        TargetKind::LiveIssue | TargetKind::ArchivedIssue => {
            let context = vault_root.map_or_else(
                || target.path().display().to_string(),
                |root| crate::graph::vault_relative_from_root(root, target.path()),
            );
            crate::issue::parse_issue(&context, text)
                .map_err(|error| SnapshotError::Source(error.to_string()))?;
        }
    }
    Ok(())
}

/// The leading frontmatter block of one text: its raw content when the
/// text opens with `---`, `None` when the whole text is the body. The
/// canonical raw splitter decides, so a BOM, a CRLF opener and a `...`
/// closer read as the one shape every other surface reads.
fn leading_frontmatter_block(text: &str) -> Result<Option<&str>, crate::parse::ParseError> {
    Ok(crate::parse::split_frontmatter_raw(text)?.0)
}

/// The first key of a raw frontmatter block, for the refusal that names
/// the block it will not let a body edit create or remove. Best-effort
/// by design: a canonical block opens with `key: value`, and a shape the
/// scan cannot label still refuses — only the label is lost.
fn first_frontmatter_key(raw: &str) -> Option<&str> {
    raw.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .and_then(|line| line.split_once(':'))
        .map(|(key, _)| key.trim())
        .filter(|key| !key.is_empty())
}

/// The register invariant on a produced text: a registered file carries no
/// frontmatter, so any write to one refuses a result that opens with a
/// frontmatter block at byte 0 — whatever operation produced it. Naming
/// the block's first key tells the caller what the write would have
/// introduced. The check is absolute: a file that already carries a block
/// is in a conflicting state (the read surface reports it), and a write
/// does not add a second identity to it.
pub(crate) fn refuse_register_frontmatter(
    context: ProtectionContext,
    text: &str,
) -> Result<(), String> {
    if !context.is_registered() {
        return Ok(());
    }
    let block = leading_frontmatter_block(text).map_err(|error| error.to_string())?;
    let Some(raw) = block else {
        return Ok(());
    };
    let named = match first_frontmatter_key(raw) {
        Some(key) => {
            format!("the write would give a registered file a frontmatter block (first key {key})")
        }
        None => "the write would give a registered file a frontmatter block".to_string(),
    };
    Err(format!(
        "{named}: a registered file carries no frontmatter and nask will not create one; the \
         register entry owns the file's identity"
    ))
}

/// The frontmatter-shape guard of one body edit: the leading `---` block
/// is the frontmatter operations' surface — setting a field creates one
/// on a document that has none, and removing the last field drops it —
/// so a body operation may not change whether the target opens with one.
/// The comparison is a RESULT check on the input and the produced text:
/// every splice kind (insert, update, replace, delete, and the prose
/// `search_replace` that rides the line seam) is bounded by it without
/// naming any of them.
fn validate_frontmatter_shape(before: &str, after: &str) -> Result<(), String> {
    let parse_error = |error: crate::parse::ParseError| error.to_string();
    let before_block = leading_frontmatter_block(before).map_err(parse_error)?;
    let after_block = leading_frontmatter_block(after).map_err(parse_error)?;
    // The guidance names only routes the caller can take on this target:
    // the frontmatter operations refuse a plain file, so pointing at them
    // would answer a refusal with a second refusal.
    let named = |verb: &str, raw: &str, option: &str| match first_frontmatter_key(raw) {
        Some(key) => format!(
            "the edit would {verb} a frontmatter block (first key {key}): a body edit may \
             not change the target's frontmatter shape; {option}"
        ),
        None => format!(
            "the edit would {verb} a frontmatter block: a body edit may not change the \
             target's frontmatter shape; {option}"
        ),
    };
    match (before_block, after_block) {
        (None, Some(raw)) => Err(named(
            "create",
            raw,
            "drop the frontmatter-shaped lines from the payload, or make the file a nask \
             document if it is meant to carry managed metadata",
        )),
        (Some(raw), None) => Err(named(
            "remove",
            raw,
            "keep the block's lines out of the edit, or make the file a nask document if it \
             is meant to carry managed metadata",
        )),
        _ => Ok(()),
    }
}

/// Attribution of one produced-text check: the byte spans of the
/// pre-edit text the operations replaced, and section titles the
/// operations explicitly addressed (element-scoped removal).
pub(crate) struct ProducedTextAddressing<'a> {
    /// Byte spans (pre-edit coordinates) the resolved operations replaced.
    pub spans: &'a [std::ops::Range<usize>],
    /// Section titles whose removal an operation explicitly addressed.
    pub titles: &'a [String],
}

/// The produced-text gate of one edit (every target kind, every seam):
/// the output parses, a registered target's output carries no frontmatter
/// block at byte 0, the managed-tail fold integrity holds, the conservation
/// guard passes, and the markdown delta is collected. The
/// delta returns as findings for the payload; the strict write mode
/// refuses on a non-empty delta instead. The markdown delta is collected
/// under the target's span ownership: a kind that owns no managed span
/// (plain Markdown) lints its user `## Comments` region as ordinary
/// content, so findings introduced there are seen and reported.
#[expect(
    clippy::too_many_arguments,
    reason = "the gate threads the vault root, context, target, texts, rules, mode, and \
              addressing; one wrapper struct would only rename the arguments"
)]
pub(crate) fn validate_produced_text(
    vault_root: Option<&Path>,
    context: ProtectionContext,
    target: &Target,
    before: &str,
    text: &str,
    rules: &crate::lint::MarkdownRules,
    mode: crate::conformance::ConformanceWrites,
    addressing: &ProducedTextAddressing<'_>,
) -> Result<Vec<crate::lint::Finding>, SnapshotError> {
    validate_source(vault_root, target, text)?;
    refuse_register_frontmatter(context, text).map_err(SnapshotError::Source)?;
    let span = crate::edit_ops::SpanOwnership::for_context(context);
    lint_output_checked(before, text, rules, span, mode, addressing).map_err(SnapshotError::Source)
}

/// The markdown-output gate shared by the edit seams and the formatter:
/// fold integrity and the produced-text conservation guard are hard in
/// every mode; the newly introduced markdown findings are returned —
/// the strict mode refuses them, the default mode demotes them to the
/// payload's warnings. `span` scopes the comments-span mask: only a
/// managed span masks its `## Comments` region from the rules.
fn lint_output_checked(
    before: &str,
    text: &str,
    rules: &crate::lint::MarkdownRules,
    span: crate::edit_ops::SpanOwnership,
    mode: crate::conformance::ConformanceWrites,
    addressing: &ProducedTextAddressing<'_>,
) -> Result<Vec<crate::lint::Finding>, String> {
    // Managed-tail fold integrity is a write invariant: a mutation that
    // introduces stray `</details>` closers OR unclosed `<details>`
    // blocks (a section range or splice that split a folded tail block,
    // or an opener whose closer never arrives) is rejected as an ERROR,
    // not accepted with a post-write warning. Pre-existing damage stays
    // tolerated by the same baseline rule.
    let new_damage = crate::fold::new_details_damage(before, text, span);
    if new_damage > 0 {
        return Err(format!(
            "edited output would damage the managed tail: {new_damage} new </details> \
             defect(s) — a stray closer or an unclosed block (fold integrity is a write \
             invariant)"
        ));
    }
    // The produced-text conservation guard: the transform must not drop
    // content it was not asked to remove (attribution: replaced spans and
    // explicitly addressed sections).
    crate::conservation::check_produced_text(
        before,
        text,
        addressing.spans,
        addressing.titles,
        span,
    )?;
    let baseline = crate::lint::lint_markdown_scoped(before, rules, span);
    let findings = crate::lint::lint_markdown_scoped(text, rules, span);
    let findings = new_lint_findings(&baseline, &findings);
    if findings.is_empty() {
        return Ok(findings);
    }
    if mode == crate::conformance::ConformanceWrites::Block {
        let summary = findings
            .iter()
            .map(|finding| {
                format!(
                    "{} at line {}: {}",
                    finding.rule, finding.line, finding.message
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!("edited output is not lint-clean: {summary}"));
    }
    Ok(findings)
}

/// The formatter's own strict gate: fold integrity, the conservation
/// guard, and the new-findings refusal — the `vault fmt` safety model,
/// which the write-mode demotion never relaxes.
pub(crate) fn lint_output_with_rules(
    before: &str,
    text: &str,
    rules: &crate::lint::MarkdownRules,
    span: crate::edit_ops::SpanOwnership,
) -> Result<(), String> {
    lint_output_checked(
        before,
        text,
        rules,
        span,
        crate::conformance::ConformanceWrites::Block,
        &ProducedTextAddressing {
            spans: &[],
            titles: &[],
        },
    )?;
    Ok(())
}

/// Re-run the produced-text gate and the artifact pass on the FINAL text
/// about to be persisted, returning the payload warnings (the delta
/// only — pre-existing findings stay `validate`'s report).
#[expect(
    clippy::too_many_arguments,
    reason = "the persist seam already threads vault/target/before/after/rules/mode/spans; \
              one struct would only rename the arguments"
)]
pub(crate) fn final_artifact_warnings(
    vault: &Vault,
    target: &Target,
    before: &str,
    after: &str,
    rules: &crate::lint::MarkdownRules,
    mode: crate::conformance::ConformanceWrites,
    addressed_spans: &[std::ops::Range<usize>],
    display_path: &str,
) -> Result<Vec<crate::warning::Warning>, EditBatchError> {
    let new_lint = validate_produced_text(
        Some(&vault.root),
        target.protection_context(vault),
        target,
        before,
        after,
        rules,
        mode,
        &ProducedTextAddressing {
            spans: addressed_spans,
            titles: &[],
        },
    )
    .map_err(|error| EditBatchError::InvalidOutput(error.to_string()))?;
    let mut warnings: Vec<crate::warning::Warning> = new_lint
        .iter()
        .map(|finding| crate::warning::Warning::from_finding(finding, display_path))
        .collect();
    warnings.extend(
        effective_schema_warnings(vault, target, before, after, mode)
            .map_err(|error| EditBatchError::InvalidOutput(error.to_string()))?,
    );
    Ok(warnings)
}

/// The artifact-warning pass of the edit seams: the schema violations
/// and Error-severity conformance findings the mutation INTRODUCES, as
/// structured warnings. Pre-existing findings are tolerated and stay
/// `validate`'s report (the payload carries the delta only). Under the
/// strict write mode a newly introduced finding is a hard refusal
/// instead.
pub(crate) fn effective_schema_warnings(
    vault: &Vault,
    target: &Target,
    before: &str,
    text: &str,
    mode: crate::conformance::ConformanceWrites,
) -> Result<Vec<crate::warning::Warning>, SnapshotError> {
    let delta = schema_conformance_delta(vault, target, before, text)?;
    if mode == crate::conformance::ConformanceWrites::Block
        && let Some(first) = delta.newly.first()
    {
        return Err(SnapshotError::Source(format!(
            "{}: {}",
            first.rule, first.message
        )));
    }
    Ok(delta.newly)
}

/// The formatter's strict schema/conformance gate: the same delta,
/// refused on any newly introduced finding (the `vault fmt` safety
/// model, which the write-mode demotion never relaxes).
pub(crate) fn validate_effective_schema(
    vault: &Vault,
    target: &Target,
    before: &str,
    text: &str,
) -> Result<Vec<String>, SnapshotError> {
    let delta = schema_conformance_delta(vault, target, before, text)?;
    if let Some(first) = delta.newly.first() {
        return Err(SnapshotError::Source(format!(
            "{}: {}",
            first.rule, first.message
        )));
    }
    Ok(delta
        .tolerated
        .iter()
        .map(|warning| format!("{}: {}", warning.rule, warning.message))
        .collect())
}

/// The schema + conformance delta of one produced text: pre-existing
/// findings (tolerated) separated from newly introduced ones (the
/// payload's warnings, or the strict mode's refusal set).
struct SchemaDelta {
    /// Pre-existing findings (tolerated; not part of the payload).
    tolerated: Vec<crate::warning::Warning>,
    /// Newly introduced findings.
    newly: Vec<crate::warning::Warning>,
}

/// The schema comparison is one-for-one against the pre-edit violation
/// list ([`crate::schema::validate_doc_errors`]), so a pre-existing
/// violation cannot mask a newly introduced one; the conformance
/// comparison reuses [`new_lint_findings`] over the converted findings,
/// exactly like the markdown gate.
#[expect(
    clippy::too_many_lines,
    reason = "the schema and conformance deltas share the parsed before/after pair and the resolved spec; the body is data plumbing"
)]
fn schema_conformance_delta(
    vault: &Vault,
    target: &Target,
    before: &str,
    text: &str,
) -> Result<SchemaDelta, SnapshotError> {
    let mut delta = SchemaDelta {
        tolerated: Vec::new(),
        newly: Vec::new(),
    };
    // Plain Markdown owns no doc-shaped contract: no frontmatter field
    // inventory and no doc-type section manifest. A register entry is
    // repository-authored too, but it is typed: its derived `{type, title}`
    // view runs the same schema and conformance delta as any doc.
    if target.kind() == TargetKind::PlainMarkdown {
        return Ok(delta);
    }
    let display_path = crate::graph::vault_relative_path(vault, target.path());
    let document =
        Document::parse(text).map_err(|error| SnapshotError::Source(error.to_string()))?;
    let before_document =
        Document::parse(before).map_err(|error| SnapshotError::Source(error.to_string()))?;
    let schema =
        crate::doc::load_schema(vault).map_err(|error| SnapshotError::Source(error.to_string()))?;
    let register = crate::target::RegisterSnapshot::load(vault);
    let context = register.context(vault, target.kind(), target.path());
    let is_issue = matches!(
        target.kind(),
        TargetKind::LiveIssue | TargetKind::ArchivedIssue
    );
    let (registered_view, before_registered_view) = if context.is_registered() {
        let declared_type = register
            .declared_type(vault, target.path())
            .unwrap_or_default()
            .to_string();
        (
            Some(crate::doc::registered_doc_view(
                target.path(),
                &document.body,
                &declared_type,
            )),
            Some(crate::doc::registered_doc_view(
                target.path(),
                &before_document.body,
                &declared_type,
            )),
        )
    } else {
        (None, None)
    };
    let doc_type = if is_issue {
        "issue".to_string()
    } else if let Some(view) = &registered_view {
        view.declared_type.clone()
    } else {
        document
            .frontmatter
            .as_ref()
            .and_then(|frontmatter| {
                frontmatter
                    .get(serde_yaml::Value::String("type".to_string()))
                    .and_then(serde_yaml::Value::as_str)
            })
            .unwrap_or("doc")
            .to_string()
    };
    let empty = serde_yaml::Mapping::new();
    let frontmatter = match (&registered_view, &document.frontmatter) {
        (Some(view), _) => &view.frontmatter,
        (None, Some(frontmatter)) => frontmatter,
        (None, None) => {
            return Err(SnapshotError::Source("missing frontmatter".to_string()));
        }
    };
    let before_frontmatter = match (&before_registered_view, &before_document.frontmatter) {
        (Some(view), _) => Some(&view.frontmatter),
        (None, frontmatter) => frontmatter.as_ref(),
    };
    let current_scope = match &registered_view {
        Some(view) => crate::conformance::SpecScope {
            title: view.title_context(),
            owns_managed_sections: false,
        },
        None => crate::conformance::SpecScope::docs_tree(frontmatter),
    };
    let before_scope = match &before_registered_view {
        Some(view) => crate::conformance::SpecScope {
            title: view.title_context(),
            owns_managed_sections: false,
        },
        None => crate::conformance::SpecScope::docs_tree(before_frontmatter.unwrap_or(&empty)),
    };

    // Schema violations, one-for-one against the baseline.
    let mut tolerated: Vec<String> = before_frontmatter.map_or_else(Vec::new, |frontmatter| {
        crate::schema::validate_doc_errors(&schema, &doc_type, frontmatter)
            .iter()
            .map(ToString::to_string)
            .collect()
    });
    for error in crate::schema::validate_doc_errors(&schema, &doc_type, frontmatter) {
        let message = error.to_string();
        let warning = crate::warning::Warning::new(
            "SCHEMA",
            crate::warning::WarningSeverity::Error,
            display_path.as_str(),
            0,
            0,
            message.clone(),
        );
        if let Some(position) = tolerated.iter().position(|baseline| *baseline == message) {
            tolerated.remove(position);
            delta.tolerated.push(warning);
        } else {
            delta.newly.push(warning);
        }
    }

    let config = vault.conformance_config();
    let doc_sections = vault
        .doc_sections_config()
        .map_err(|error| SnapshotError::Source(error.to_string()))?;
    let spec = if is_issue {
        Some(crate::schema::issue_spec_with(&schema.issue_fields))
    } else {
        schema.doc_types.get(&doc_type).cloned()
    };
    if let Some(spec) = spec {
        let baseline_findings = before_frontmatter.map_or_else(Vec::new, |frontmatter| {
            conformance_as_lint_findings(
                &spec,
                &config,
                &doc_sections,
                &doc_type,
                frontmatter,
                before,
                before_scope,
            )
        });
        let findings = conformance_as_lint_findings(
            &spec,
            &config,
            &doc_sections,
            &doc_type,
            frontmatter,
            text,
            current_scope,
        );
        let new_errors: Vec<crate::lint::Finding> =
            new_lint_findings(&baseline_findings, &findings)
                .into_iter()
                .filter(|finding| finding.severity == crate::lint::Severity::Error)
                .collect();
        for finding in new_errors {
            delta.newly.push(crate::warning::Warning::new(
                finding.rule.clone(),
                crate::warning::WarningSeverity::Error,
                display_path.as_str(),
                finding.line,
                finding.column,
                finding.message,
            ));
        }
    }
    Ok(delta)
}

/// The conformance findings of one text as [`crate::lint::Finding`]s —
/// the same conversion `lint_markdown` applies (`lint.rs`), so the shared
/// [`new_lint_findings`] delta runs over one shape.
fn conformance_as_lint_findings(
    spec: &crate::schema::DocType,
    config: &crate::conformance::ConformanceConfig,
    doc_sections: &crate::doc_sections::DocSectionsConfig,
    doc_type: &str,
    frontmatter: &serde_yaml::Mapping,
    text: &str,
    scope: crate::conformance::SpecScope<'_>,
) -> Vec<crate::lint::Finding> {
    crate::conformance::check_spec_with(
        spec,
        config,
        doc_sections,
        doc_type,
        frontmatter,
        text,
        scope,
    )
    .into_iter()
    .map(|finding| crate::lint::Finding {
        rule: finding.rule.to_string(),
        severity: finding.severity,
        line: finding.line,
        column: 0,
        message: finding.message,
    })
    .collect()
}

/// The new-findings-vs-baseline diff: findings the mutation
/// INTRODUCED vs the pre-edit baseline, keyed by `(rule, message)` count.
/// Shared by the lint-output gate, the schema/conformance gate, the
/// rename verification report, and the fmt gates, so every
/// seam reports the same honest delta.
///
/// Message keys normalise embedded line references (`… at line 12` →
/// `… at line N`, see [`normalize_line_references`]): a mutation that
/// shifts lines changes the positions a message quotes (MD080's
/// colliding-heading line, MD053's duplicate definition, MD091's HTML
/// block opener, the DETAILS tail rule), and an exact-message key would
/// misread the SAME finding as introduced — refusing legitimate
/// line-shifting mutations. The count keying is unchanged, so a finding
/// genuinely introduced by the mutation still raises its normalised
/// count and is reported.
pub(crate) fn new_lint_findings(
    baseline: &[crate::lint::Finding],
    current: &[crate::lint::Finding],
) -> Vec<crate::lint::Finding> {
    let mut baseline_counts = BTreeMap::new();
    for finding in baseline {
        *baseline_counts
            .entry(finding_key(finding))
            .or_insert(0usize) += 1;
    }
    let mut current_counts = BTreeMap::new();
    current
        .iter()
        .filter_map(|finding| {
            let key = finding_key(finding);
            let count = current_counts.entry(key.clone()).or_insert(0usize);
            *count += 1;
            (*count > baseline_counts.get(&key).copied().unwrap_or(0)).then(|| finding.clone())
        })
        .collect()
}

/// The comparison key of one finding: its rule plus its message with
/// embedded line references normalised.
fn finding_key(finding: &crate::lint::Finding) -> (String, String) {
    (
        finding.rule.clone(),
        normalize_line_references(&finding.message),
    )
}

/// Replace every `line <digits>` reference in a finding message with
/// `line N`. Line references shift with the lines they name, so
/// normalising them keeps a pre-existing finding's identity across a
/// line-shifting mutation (the finding's own `line` field is not part of
/// the key, exactly as before).
fn normalize_line_references(message: &str) -> String {
    const TOKEN: &str = "line ";
    let mut normalized = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(index) = rest.find(TOKEN) {
        let after = &rest[index + TOKEN.len()..];
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        normalized.push_str(&rest[..index]);
        if digits == 0 {
            // A `line ` token with no number after it: keep it verbatim.
            normalized.push_str(TOKEN);
            rest = after;
            continue;
        }
        normalized.push_str("line N");
        rest = &after[digits..];
    }
    normalized.push_str(rest);
    normalized
}

/// Build the snapshot's section model: the document heading tree with
/// the managed comments span scoped out for target kinds that can own
/// one (the span is a tool-owned thread, not document structure). A
/// plain target owns no span — a user section named `Comments` there is
/// ordinary content — so its raw heading tree stands unchanged.
fn build_sections(
    body: &str,
    body_offset: usize,
    text: &str,
    span: crate::edit_ops::SpanOwnership,
) -> Vec<SnapshotSection> {
    fn visit(
        headings: &[parse::Heading],
        parent: &[String],
        body_offset: usize,
        lines: &[(usize, usize)],
        sections: &mut Vec<SnapshotSection>,
    ) {
        for heading in headings {
            let mut path = parent.to_vec();
            path.push(heading.title.clone());
            let start = body_offset + heading.start;
            let end = body_offset + heading.end;
            let start_line = line_for_start(lines, start);
            let end_line = line_for_end(lines, end);
            sections.push(SnapshotSection {
                path: path.clone(),
                level: heading.level,
                start,
                end,
                start_line,
                end_line,
            });
            visit(&heading.children, &path, body_offset, lines, sections);
        }
    }
    let lines = crate::line_edit::byte_ranges(text);
    let mut sections = Vec::new();
    let headings = if span == crate::edit_ops::SpanOwnership::Unowned {
        crate::parse::headings(body)
    } else {
        crate::fold::span_scoped_headings(body)
    };
    visit(&headings, &[], body_offset, &lines, &mut sections);
    sections
}

fn line_for_start(lines: &[(usize, usize)], offset: usize) -> usize {
    lines
        .iter()
        .position(|&(start, end)| offset >= start && offset < end)
        .map_or_else(|| lines.len().max(1), |index| index + 1)
}

fn line_for_end(lines: &[(usize, usize)], offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    if let Some(index) = lines.iter().position(|&(start, _)| offset <= start) {
        return index.max(1);
    }
    lines
        .iter()
        .position(|&(_, end)| offset <= end)
        .map_or_else(|| lines.len().max(1), |index| index + 1)
}

fn canonical_target(vault: &Vault, target: &Target) -> Result<(Target, PathBuf), SnapshotError> {
    let root = fs::canonicalize(&vault.root)?;
    let input = target.path();
    let path = if input.is_absolute() {
        input.to_path_buf()
    } else {
        vault.root.join(input)
    };
    let canonical = fs::canonicalize(&path)?;
    if !canonical.starts_with(&root) {
        return Err(SnapshotError::InvalidPath(path));
    }
    if crate::storage::is_storage_path(vault, &canonical) {
        return Err(SnapshotError::InvalidPath(path));
    }
    let safe_target = match target {
        Target::ImportedDoc { id, .. } => Target::ImportedDoc {
            path: canonical.clone(),
            id: id.clone(),
        },
        Target::LiveIssue { id, .. } => Target::LiveIssue {
            path: canonical.clone(),
            id: id.clone(),
        },
        Target::PlainMarkdown { .. } => Target::PlainMarkdown {
            path: canonical.clone(),
        },
        Target::ArchivedIssue { id, .. } => Target::ArchivedIssue {
            id: id.clone(),
            archive_path: canonical.clone(),
        },
    };
    Ok((safe_target, canonical))
}

/// The shared keyed-flock body: create the git-ignored
/// `.nask/locks/` directory, digest the key, open the lock file
/// create/read/write WITHOUT truncation, then take the blocking
/// `File::lock`. Every lock surface acquires through here, so the
/// concurrency discipline — lock dir, key digest, open flags, blocking
/// acquire — has exactly ONE site; a policy change cannot miss a
/// copy silently (a missed lock is a concurrency hazard, not a compile
/// error). Lock keys and file names match the per-surface lock bodies.
fn lock_keyed(vault: &Vault, key: &str) -> std::io::Result<File> {
    let lock_dir = vault.root.join(".nask").join("locks");
    fs::create_dir_all(&lock_dir)?;
    let digest = version_for(key);
    let lock_path = lock_dir.join(format!("{digest}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)?;
    file.lock()?;
    Ok(file)
}

/// Lock observation — the seam a test uses to prove a transaction still
/// holds a key at a chosen moment: whether `key` is held through some other
/// open file description. The probe opens the lock file exactly as
/// [`lock_keyed`] does and takes a non-blocking exclusive lock; a free key
/// is acquired and released immediately, so a probe never leaves a holder
/// behind and never waits.
///
/// The lock-file layout must keep mirroring [`lock_keyed`]: a drift makes
/// the probe address a different file, and its caller then reports the
/// expected key as never held — a loud bounded failure, never a false pass.
#[doc(hidden)]
pub fn key_is_held(vault: &Vault, key: &str) -> std::io::Result<bool> {
    let lock_dir = vault.root.join(".nask").join("locks");
    fs::create_dir_all(&lock_dir)?;
    let digest = version_for(key);
    let lock_path = lock_dir.join(format!("{digest}.lock"));
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

pub(crate) fn lock_target(vault: &Vault, target: &Target) -> std::io::Result<File> {
    let key = match target {
        Target::LiveIssue { id, .. } => issue_key(id),
        _ => path_key(target.path()),
    };
    lock_keyed(vault, &key)
}

/// The one construction of a per-issue lock key. Every issue-keyed surface
/// — the per-issue writer, the delete and restore entry points, the
/// transaction's issue-key pass — builds its key here, so a key held for a
/// transaction and a key a writer requests are literally one lock file.
///
/// The argument is the frontmatter `id` of the bytes the operation acts on,
/// never a caller's raw spelling: `find_issue_path` also resolves a full
/// `<ID>-<slug>` stem, and a surface that locked that spelling would hold a
/// key no writer takes. The delete entry point reads the id out of the file
/// it resolved and revalidates it under the key; restore's trash fold
/// matches records by exact id, so the id it locks is the record's id by
/// construction. The writer entry points carry it on the parsed `Issue`.
///
/// # The order invariant
///
/// No holder of `issue:<id>` acquires a `path:` key that names a content
/// file or a destination directory. The archive-log path key is the one
/// permitted, terminal acquisition (`issue → archive`), which keeps the
/// class relation a strict order — directory, file, issue, archive log —
/// and the order acyclic.
fn issue_key(id: &str) -> String {
    format!("issue:{id}")
}

/// The one rendering of a path-keyed lock: `path:<canonical>`, where the
/// canonical form resolves the longest existing prefix and appends the
/// components that do not exist yet literally (so an absent destination
/// still renders). A path that does not resolve at all keeps its lexical
/// form.
///
/// The three content-file key surfaces render here — [`lock_target`],
/// [`lock_target_path`] and [`sorted_path_keys`] — so one file has one lock
/// file whatever spelling the caller used. The walk spells a document as
/// its docs root joined (`docs/<stem>.md`) while a derived destination is
/// resolved; without one rendering those are two lock files for one file,
/// and exclusion is silently lost. Identity is unaffected: graph node
/// names, the plan's relative forms, emitted link destinations and the
/// report keep the walked spelling — only the lock key is canonical.
fn path_key(path: &Path) -> String {
    let canonical = crate::doc::resolve_existing_prefix(path).unwrap_or_else(|| path.to_path_buf());
    format!("path:{}", canonical.display())
}

pub(crate) fn lock_target_path(vault: &Vault, target_path: &Path) -> std::io::Result<File> {
    lock_keyed(vault, &path_key(target_path))
}

/// The path-keyed lock strings of `paths`, ascending and deduplicated —
/// the one order in which a multi-file transaction may acquire file keys.
///
/// The order is over the rendered keys, the strings actually locked, so it
/// stays total and deterministic: two spellings of one file collapse to one
/// member before the sort rather than racing as two.
fn sorted_path_keys(paths: &[PathBuf]) -> Vec<String> {
    let mut keys = paths.iter().map(|path| path_key(path)).collect::<Vec<_>>();
    keys.sort();
    keys.dedup();
    keys
}

/// The file-key set of a move transaction: the source file, the
/// destination file, and every planned inbound doc or plain-Markdown
/// target, ascending and deduplicated. The destination is a key even
/// when the file does not exist yet — the key is the path string.
///
/// The source member carries two properties beyond membership, plus the
/// mechanism that makes them effective. It serialises two moves of the
/// same source: the trigger is reachable when one plan is a strict subset
/// of the other — a stem-preserving category move makes an inbound
/// rewrite a no-op, so the file drops from that plan — and the loser then
/// fails `NotFound` after its rewrites committed, leaving links repointed
/// at a path never created. It excludes a concurrent in-place writer of
/// the source: the real window is the check-to-rename syscall gap, where
/// an unheld move can take the file after the writer's existence check
/// and the writer's rename then re-creates the source path. The re-read
/// after the pass binds to the file only because this key guards it —
/// the binding is the mechanism, not a third property.
///
/// Issue-keyed inbound targets are excluded from this set: they are a
/// separate key class the same transaction acquires in
/// [`transaction_issue_keys`] after the path pass. The class order holds
/// because no holder of `issue:<id>` acquires a `path:` key that names a
/// content file or a destination directory; the archive-log path key is the
/// one permitted, terminal acquisition.
///
/// The moved body's re-anchored path targets are members for the same
/// reason as the inbound paths: a concurrent move of a forward target must
/// not land between the plan and the batch write, or the emitted
/// destination names a path the target has left.
fn transaction_file_keys(
    source: &Path,
    destination: &Path,
    plan: &crate::doc::InboundPlan,
    forward: &[crate::doc::ForwardTarget],
) -> Vec<String> {
    sorted_path_keys(&transaction_file_paths(source, destination, plan, forward))
}

fn transaction_file_paths(
    source: &Path,
    destination: &Path,
    plan: &crate::doc::InboundPlan,
    forward: &[crate::doc::ForwardTarget],
) -> Vec<PathBuf> {
    let mut paths = vec![source.to_path_buf(), destination.to_path_buf()];
    paths.extend(
        plan.iter()
            .filter_map(|(address, _, _, _)| address.path_target().map(Path::to_path_buf)),
    );
    // A forward member joins the pass its class already owns: the sorted,
    // deduplicated pass above, never a third pass of its own.
    paths.extend(forward.iter().filter_map(|target| match target {
        crate::doc::ForwardTarget::Path { abs, .. } => Some(abs.clone()),
        crate::doc::ForwardTarget::Issue { .. } => None,
    }));
    paths
}

/// Acquire every key in `paths` in one ascending, deduplicated pass and
/// return the guards. The caller binds them to a named variable so they
/// live to the end of the transaction; binding to `_` would drop them
/// immediately.
pub(crate) fn lock_path_keys_sorted(
    vault: &Vault,
    paths: &[PathBuf],
) -> std::io::Result<Vec<File>> {
    lock_keys_sorted(vault, &sorted_path_keys(paths))
}

/// The issue-key set of a move transaction: every planned inbound
/// issue-keyed target and every forward issue target, ascending and
/// deduplicated, each built by [`issue_key`] so it is the key the
/// per-issue writer takes.
///
/// The set is a separate block from [`transaction_file_keys`]: the
/// transaction's one ordered list is the path block then this block, and
/// it holds both to its end. The order cannot close a cycle because no
/// holder of `issue:<id>` acquires a `path:` key that names a content file
/// or a destination directory — the archive-log path key is the one
/// permitted, terminal acquisition.
fn transaction_issue_keys(
    plan: &crate::doc::InboundPlan,
    forward: &[crate::doc::ForwardTarget],
) -> Vec<String> {
    let mut keys = plan
        .iter()
        .filter_map(|(address, _, _, _)| match address {
            crate::doc::InboundRewrite::Issue(id) => Some(issue_key(id)),
            _ => None,
        })
        .collect::<Vec<_>>();
    keys.extend(forward.iter().filter_map(|target| match target {
        crate::doc::ForwardTarget::Issue { id, .. } => Some(issue_key(id)),
        crate::doc::ForwardTarget::Path { .. } => None,
    }));
    keys.sort();
    keys.dedup();
    keys
}

/// Acquire a move transaction's whole issue-key set (see
/// [`transaction_issue_keys`]) in one ascending, deduplicated pass and
/// return the guards. The caller binds them to a named variable so they
/// live to the end of the transaction.
pub(crate) fn lock_issue_keys_sorted(
    vault: &Vault,
    plan: &crate::doc::InboundPlan,
    forward: &[crate::doc::ForwardTarget],
) -> std::io::Result<Vec<File>> {
    lock_keys_sorted(vault, &transaction_issue_keys(plan, forward))
}

/// A move transaction's whole key set as ONE ordered list: the ascending
/// path block ([`transaction_file_keys`]) followed by the ascending issue
/// block ([`transaction_issue_keys`]).
///
/// The concatenation order IS the acquisition order — [`lock_keys_sorted`]
/// iterates the slice it is given and never sorts — so the class
/// precedence is an artifact a test pins, never a convention each caller
/// could reorder. A third pass, or an extra acquisition call beside the
/// list, would defer a member past keys another transaction already
/// holds: the ordered list is pinned by
/// `lock_key_tests::a_forward_target_joins_the_pass_its_class_owns`, and
/// the acquisition point by
/// `c1d_a_separate_forward_key_pass_deadlocks`.
///
/// The config key is deliberately NOT a member here: a registered-file
/// rename takes it terminal, after this whole path-and-issue set, through
/// the single config lock in [`crate::config_edit::rewrite_managed_path`].
/// Putting the config path in the move key set would invert the class
/// order against another transaction that holds the config lock while
/// waiting on a file key; the pin is the lock-order test in
/// `doc_lifecycle_test` (`the_register_rewrite_takes_the_config_lock_terminal_and_blocks_another_writer`).
pub(crate) fn move_transaction_keys(
    source: &Path,
    destination: &Path,
    plan: &crate::doc::InboundPlan,
    forward: &[crate::doc::ForwardTarget],
) -> Vec<String> {
    let mut keys = transaction_file_keys(source, destination, plan, forward);
    keys.extend(transaction_issue_keys(plan, forward));
    keys
}

pub(crate) fn lock_keys_sorted(vault: &Vault, keys: &[String]) -> std::io::Result<Vec<File>> {
    let mut guards = Vec::with_capacity(keys.len());
    for key in keys {
        guards.push(lock_keyed(vault, key)?);
    }
    Ok(guards)
}

pub(crate) fn lock_issue(vault: &Vault, id: &str) -> std::io::Result<File> {
    lock_keyed(vault, &issue_key(id))
}

/// Per-archive-path flock shared by every archive writer across all
/// processes on the vault (CLI, MCP server, and the concurrency tests).
/// The JSONL read-validate-rename cycle is one critical section, so two
/// concurrent appenders can never both rename over the same old log and
/// drop the other's record. Lock files land in the
/// git-ignored `.nask/locks/`, keyed by the archive path's digest — the
/// same path-keyed machinery as [`lock_target_path`] (the shared
/// [`lock_keyed`] body).
pub(crate) fn lock_archive_path(vault: &Vault, archive_path: &Path) -> std::io::Result<File> {
    lock_keyed(vault, &format!("path:{}", archive_path.display()))
}

/// Per-vault index-build flock shared by every index rebuilder across
/// all processes on the vault (CLI search, MCP server, `doctor --fix`).
/// `index::build`'s critical section — remove the index
/// directory, `create_in_dir`, writer, commit, snapshot — reads,
/// replaces, and rewrites `.nask/index` wholesale, so two concurrent
/// rebuilders race tantivy's directory lock and crash with `LockBusy` /
/// killed-writer / missing meta.json. Lock files land in the git-ignored
/// `.nask/locks/`, keyed by the index directory's digest — the same
/// path-keyed machinery as [`lock_archive_path`] (the shared
/// [`lock_keyed`] body).
pub(crate) fn lock_index_build(vault: &Vault) -> std::io::Result<File> {
    lock_keyed(
        vault,
        &format!("index-build:{}", vault.index_dir().display()),
    )
}

/// The shared archive-append gateway: acquire the per-archive-path flock
/// (the same lock `archive::append_line` uses, so a caller
/// that enters via this seam coordinates with every other archive
/// writer), then run the validated-temp-plus-rename append.
///
/// `log` may be a bare filename (`closed.jsonl` / `trash.jsonl` —
/// resolved against the vault's default archive directory) or an
/// absolute path. Exposed for nask-core's concurrency tests to drive the
/// same serialized seam as the CLI and MCP callers.
///
/// # Errors
///
/// [`crate::archive::ArchiveError::Io`] when the lock or the append
/// fails; [`crate::archive::ArchiveError::Config`] when a bare `log`
/// filename cannot be resolved for this vault.
pub fn append_archive_line(
    vault: &Vault,
    log: &Path,
    line: &str,
) -> Result<(), crate::archive::ArchiveError> {
    let path = if log.is_absolute() {
        log.to_path_buf()
    } else {
        crate::archive::archive_path_for_log(vault, &log.to_string_lossy())
    };
    let _lock = lock_archive_path(vault, &path)?;
    crate::archive::append_archive_line_impl(vault, &path, &[line.to_string()]).map(|_report| ())
}

pub(crate) fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    write_atomic_with_prefix(path, text, "nask-edit")
}

/// Like [`write_atomic`], but refuses to resurrect a target that has been
/// removed inside the write window: the entry's existence is re-checked
/// immediately before the rename, so a removal landing after the
/// compare-read but before the rename is refused instead of being
/// silently undone. Used by the compare-and-swap writer
/// ([`write_atomic_checked`]); under the entity lock a concurrent removal
/// cannot occur at all, so this narrows only the lockless-removal window
/// (a bare `rm` or an external move) to the syscall gap.
pub(crate) fn write_atomic_existing(path: &Path, text: &str) -> std::io::Result<()> {
    write_atomic_impl(path, text, "nask-edit", true)
}

/// The atomic writer shared by every core write path, with a caller-owned
/// temp-file prefix (so archive temp files are attributable).
pub(crate) fn write_atomic_prefixed(path: &Path, text: &str, prefix: &str) -> std::io::Result<()> {
    write_atomic_impl(path, text, prefix, false)
}

fn write_atomic_with_prefix(path: &Path, text: &str, prefix: &str) -> std::io::Result<()> {
    write_atomic_impl(path, text, prefix, false)
}

fn write_atomic_impl(
    path: &Path,
    text: &str,
    prefix: &str,
    must_exist: bool,
) -> std::io::Result<()> {
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("target path has no parent"))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| std::io::Error::other("target path has no valid filename"))?;
    let temp = parent.join(format!(
        ".{file_name}.{prefix}-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if must_exist && fs::symlink_metadata(path).is_err() {
            // The entry is gone (a removal won the write window): the
            // rename must not bring it back.
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "the target was removed during the write window",
            ));
        }
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[derive(Debug)]
pub(crate) enum AtomicWriteError {
    Io(std::io::Error),
    Stale { actual: String },
}

fn write_checked(
    path: &Path,
    expected_text: &str,
    text: &str,
    expected_version: &str,
    target: &str,
) -> Result<(), EditBatchError> {
    match write_atomic_checked(path, expected_text, text) {
        Ok(()) => Ok(()),
        Err(AtomicWriteError::Stale { actual }) => Err(EditBatchError::Precondition(
            crate::mutation::PreconditionError::failed(target, expected_version, &actual),
        )),
        Err(AtomicWriteError::Io(error)) => Err(EditBatchError::Persist(error.to_string())),
    }
}

pub(crate) fn write_atomic_checked(
    path: &Path,
    expected_text: &str,
    text: &str,
) -> Result<(), AtomicWriteError> {
    let current = fs::read_to_string(path).map_err(AtomicWriteError::Io)?;
    if current != expected_text {
        return Err(AtomicWriteError::Stale {
            actual: version_for(&current),
        });
    }
    write_atomic_existing(path, text).map_err(AtomicWriteError::Io)
}

fn history_entry_for_doc(before: &str, after: &str) -> Option<String> {
    let before_count = history_entry_count(before);
    let after_count = history_entry_count(after);
    (after_count > before_count).then(|| "updated".to_string())
}

/// The number of entries the managed `## History` section carries.
///
/// A rename report reads the renamed document before and after the
/// transaction through this count: the writer's observed effect, not the
/// membership of the plan, is what tells a caller whether its body gained
/// a history entry (a type may manage none).
pub(crate) fn history_entry_count(text: &str) -> usize {
    let Ok((_, body)) = parse::parse_frontmatter(text) else {
        return 0;
    };
    let Some((start, end)) = parse::section_by_path(body, &["History"]) else {
        return 0;
    };
    body[start..end]
        .lines()
        .filter(|line| line.trim_start().starts_with("- "))
        .count()
}

fn static_frontmatter_classes(
    text: &str,
    kind: TargetKind,
) -> Result<BTreeMap<String, crate::target::FieldClass>, SnapshotError> {
    let (frontmatter, _) =
        parse::parse_frontmatter(text).map_err(|error| SnapshotError::Source(error.to_string()))?;
    Ok(frontmatter
        .into_iter()
        .flat_map(std::iter::IntoIterator::into_iter)
        .filter_map(|(name, _)| {
            name.as_str()
                .map(|name| (name.to_string(), crate::target::classify_field(kind, name)))
        })
        .collect())
}

fn frontmatter_classes_for(
    vault: &Vault,
    target: &Target,
    text: &str,
) -> Result<BTreeMap<String, crate::target::FieldClass>, SnapshotError> {
    let (frontmatter, _) =
        parse::parse_frontmatter(text).map_err(|error| SnapshotError::Source(error.to_string()))?;
    let Some(frontmatter) = frontmatter else {
        return Ok(BTreeMap::new());
    };
    frontmatter
        .into_iter()
        .filter_map(|(name, _)| name.as_str().map(str::to_string))
        .map(|name| {
            let class = crate::target::classify_field_for(vault, target, &name)
                .map_err(|error| SnapshotError::Source(error.to_string()))?;
            Ok((name, class))
        })
        .collect()
}

fn render_compact_document(frontmatter: &serde_yaml::Mapping, body: &str) -> String {
    let yaml = serde_yaml::to_string(frontmatter).unwrap_or_default();
    let body = body.strip_prefix('\n').unwrap_or(body);
    let body = if crate::parse::flat_headings(body)
        .iter()
        .any(|heading| heading.level == 1)
    {
        body.to_string()
    } else {
        format!("# <!-- nask compact read -->\n\n{body}")
    };
    format!("---\n{}\n---\n\n{body}", yaml.trim_end())
}

/// Errors produced while constructing a snapshot.
#[derive(Debug, Error)]
pub enum SnapshotError {
    /// The target kind is not part of the Markdown API.
    #[error("unsupported snapshot target kind: {0:?}")]
    UnsupportedKind(TargetKind),
    /// The target path escapes the vault root.
    #[error("target path is outside the vault: {0}")]
    InvalidPath(PathBuf),
    /// Filesystem access failed.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The source file is not valid UTF-8 (binary or non-UTF-8
    /// content): the read surface errors loudly naming the file — the
    /// raw bytes are never leaked.
    #[error("source is not valid UTF-8 (binary or non-UTF-8 content): {path}")]
    NotUtf8 {
        /// The offending file's path.
        path: PathBuf,
    },
    /// Source parsing, structure, or protected-range computation failed.
    #[error("source is not a valid Markdown target: {0}")]
    Source(String),
}

impl From<TargetError> for SnapshotError {
    fn from(error: TargetError) -> Self {
        Self::Source(error.to_string())
    }
}

#[cfg(test)]
mod atomic_write_tests {
    //! Injected-failure coverage for the atomic writer: each
    //! failure mode (temp-creation EACCES, rename-over-occupied-target)
    //! must surface loudly, leave the target byte-identical, and clean up
    //! its temp file; the interrupted-write proptest pins the durability
    //! invariant — the target only ever holds the OLD or the NEW bytes,
    //! never a torn mixture (the target is mutated exclusively by
    //! `rename`).

    #![expect(clippy::unwrap_used, reason = "tests unwrap freely")]

    use super::{write_atomic_existing, write_atomic_with_prefix};
    use proptest::prelude::*;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// The production temp prefix (`write_atomic`'s), reused so the
    /// leftover-scan sees exactly the production temp shape.
    const WRITE_TEST_PREFIX: &str = "nask-edit";

    /// Test-local unique-suffix counter (pid-unique dirs, case-unique).
    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn next_counter() -> u64 {
        TEST_COUNTER.fetch_add(1, Ordering::Relaxed)
    }

    /// Scan `dir` for leftover `.{name}.{prefix}-{pid}-{n}` temp files.
    fn leftover_temps(dir: &Path, name: &str) -> Vec<std::path::PathBuf> {
        let marker = format!(".{name}.{WRITE_TEST_PREFIX}-");
        let mut found = Vec::new();
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().contains(&marker) {
                    found.push(entry.path());
                }
            }
        }
        found
    }

    /// An arbitrary text strategy: any chars (multi-byte included), up to
    /// ~200 chars, so the old/new pairs cover unicode and empty inputs.
    fn arbitrary_text() -> impl Strategy<Value = String> {
        proptest::collection::vec(proptest::char::any(), 0..200)
            .prop_map(|chars| chars.into_iter().collect())
    }

    /// Restores directory permissions on drop, so a panicking assertion
    /// cannot leave the directory unwritable for later proptest cases.
    struct DirPermGuard<'a>(&'a Path);
    impl Drop for DirPermGuard<'_> {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o755));
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn temp_creation_failure_leaves_target_and_cleans_up() {
        let dir = crate::test_support::scratch_path(format!(
            "nask-atomic-eacces-{}-{}",
            std::process::id(),
            next_counter()
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("note.md");
        fs::write(&target, "old bytes").unwrap();
        // Inject EACCES on the sibling-temp creation: a read-only parent.
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        }
        let restore = DirPermGuard(&dir);
        let result = write_atomic_with_prefix(&target, "new bytes", WRITE_TEST_PREFIX);
        drop(restore);
        assert!(result.is_err(), "a read-only parent must fail the write");
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "old bytes",
            "the target keeps the old bytes on failure"
        );
        assert!(
            leftover_temps(&dir, "note.md").is_empty(),
            "no temp file is left behind"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[cfg(unix)]
    fn rename_failure_leaves_target_and_cleans_up() {
        // Inject a rename failure: the target path is occupied by a
        // non-empty directory, so `rename(temp, target)` fails loudly
        // (ENOTEMPTY) after the temp file was fully written and synced.
        let dir = crate::test_support::scratch_path(format!(
            "nask-atomic-rename-{}-{}",
            std::process::id(),
            next_counter()
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("note.md");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("occupant.txt"), "occupied").unwrap();
        let result = write_atomic_with_prefix(&target, "new bytes", WRITE_TEST_PREFIX);
        assert!(result.is_err(), "rename over a directory must fail");
        assert!(
            target.is_dir() && target.join("occupant.txt").is_file(),
            "the occupied target is untouched"
        );
        assert!(
            leftover_temps(&dir, "note.md").is_empty(),
            "no temp file is left behind"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_removed_target_is_not_resurrected_by_the_guarded_write() {
        // The removal won the write window (the entry is already gone at
        // rename time): the guarded writer must refuse and never bring
        // the entry back.
        let dir = crate::test_support::scratch_path(format!(
            "nask-atomic-removed-{}-{}",
            std::process::id(),
            next_counter()
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("note.md");
        let result = write_atomic_existing(&target, "new bytes");
        assert!(result.is_err(), "a removed target is refused");
        assert!(!target.exists(), "the removal is never undone");
        assert!(
            leftover_temps(&dir, "note.md").is_empty(),
            "no temp file is left behind"
        );
        fs::remove_dir_all(&dir).ok();
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// The interrupted-write durability invariant: after
        /// every `write_atomic` attempt — succeeded or injected-failed —
        /// the target holds the OLD or the NEW bytes exactly, and no temp
        /// file survives. Both old and new are caller-parseable inputs by
        /// construction (the caller parses what it wrote), so old-or-new
        /// bytes implies old-or-new parseable.
        #[test]
        fn interrupted_write_leaves_old_or_new_bytes(
            old in arbitrary_text(),
            new in arbitrary_text(),
            fail in proptest::bool::ANY,
        ) {
            let dir = crate::test_support::scratch_path(format!(
                "nask-atomic-prop-{}-{}",
                std::process::id(),
                next_counter()
            ));
            fs::create_dir_all(&dir).unwrap();
            let target = dir.join("note.md");
            fs::write(&target, &old).unwrap();
            let restore = DirPermGuard(&dir);
            if fail {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
                }
            }
            let result = write_atomic_with_prefix(&target, &new, WRITE_TEST_PREFIX);
            let observed = fs::read_to_string(&target).unwrap();
            if result.is_ok() {
                prop_assert_eq!(observed, new, "a successful write lands the new bytes");
            } else {
                prop_assert_eq!(observed, old, "a failed write keeps the old bytes");
            }
            prop_assert!(
                leftover_temps(&dir, "note.md").is_empty(),
                "no temp file is left behind"
            );
            // Restore permissions before the remove: the injected read-only
            // case leaves the directory 0o555, and `remove_dir_all` needs the
            // parent writable to succeed.
            drop(restore);
            fs::remove_dir_all(&dir).unwrap();
        }
    }
}

#[cfg(test)]
mod delta_tests {
    //! The new-findings delta key: line references inside messages shift
    //! with the lines they name, so the key normalises them — a
    //! pre-existing finding that merely moved stays pre-existing, while
    //! a genuinely introduced finding still reports.

    use super::{new_lint_findings, normalize_line_references};
    use crate::lint::{Finding, Severity};

    fn finding(rule: &str, line: usize, message: &str) -> Finding {
        Finding {
            rule: rule.to_string(),
            severity: Severity::Warning,
            line,
            column: 1,
            message: message.to_string(),
        }
    }

    #[test]
    fn line_references_normalise_to_a_stable_token() {
        assert_eq!(
            normalize_line_references(
                "Heading anchor 'section' collides with the heading at line 6; tail"
            ),
            "Heading anchor 'section' collides with the heading at line N; tail"
        );
        assert_eq!(
            normalize_line_references("defined on line 12"),
            "defined on line N"
        );
        assert_eq!(
            normalize_line_references("no reference here"),
            "no reference here"
        );
        assert_eq!(
            normalize_line_references("trailing line 12"),
            "trailing line N"
        );
        assert_eq!(
            normalize_line_references("a line without digits"),
            "a line without digits"
        );
    }

    #[test]
    fn a_shifted_finding_is_not_reported_as_new() {
        let baseline = vec![finding(
            "MD080",
            11,
            "Heading anchor 'section' collides with the heading at line 6; tail",
        )];
        let current = vec![finding(
            "MD080",
            12,
            "Heading anchor 'section' collides with the heading at line 7; tail",
        )];
        assert!(
            new_lint_findings(&baseline, &current).is_empty(),
            "the same finding shifted is not new"
        );
    }

    #[test]
    fn an_introduced_finding_still_reports() {
        let baseline = vec![finding(
            "MD080",
            11,
            "Heading anchor 'section' collides with the heading at line 6; tail",
        )];
        let current = vec![
            finding(
                "MD080",
                12,
                "Heading anchor 'section' collides with the heading at line 7; tail",
            ),
            finding("MD032", 3, "List should be preceded by blank line"),
        ];
        let introduced = new_lint_findings(&baseline, &current);
        assert_eq!(introduced.len(), 1, "{introduced:?}");
        assert_eq!(introduced[0].rule, "MD032");
    }

    #[test]
    fn multiplicity_survives_the_normalised_key() {
        // Two same-class findings pre-exist; a third of the same class is
        // genuinely new and must report.
        let baseline = vec![
            finding("MD080", 5, "collides with the heading at line 1"),
            finding("MD080", 9, "collides with the heading at line 1"),
        ];
        let current = vec![
            finding("MD080", 6, "collides with the heading at line 2"),
            finding("MD080", 10, "collides with the heading at line 2"),
            finding("MD080", 14, "collides with the heading at line 2"),
        ];
        let introduced = new_lint_findings(&baseline, &current);
        assert_eq!(introduced.len(), 1, "{introduced:?}");
        assert_eq!(introduced[0].line, 14);
    }
}

#[cfg(test)]
mod lock_key_tests {
    //! The move transaction's file-key set is the deterministic proof of
    //! the acquisition order: the integration deadlock test is the
    //! repetition-based regression signal.

    use super::{
        issue_key, move_transaction_keys, sorted_path_keys, transaction_file_keys,
        transaction_issue_keys,
    };
    use crate::doc::{ForwardTarget, InboundPlan, InboundRewrite};
    use std::path::PathBuf;

    /// One plan entry for the key-set rows; the key passes read only the
    /// address, so the version, body and emission base are empty.
    fn plan_entry(
        address: InboundRewrite,
        version: &str,
    ) -> (InboundRewrite, String, String, String) {
        (address, version.to_string(), String::new(), String::new())
    }

    #[test]
    fn sorted_path_keys_is_ascending_and_deduped() {
        let paths = [
            PathBuf::from("/vault/docs/zulu.md"),
            PathBuf::from("/vault/docs/alpha.md"),
            PathBuf::from("/vault/docs/zulu.md"),
            PathBuf::from("/vault/docs/mike.md"),
        ];
        assert_eq!(
            sorted_path_keys(&paths),
            vec![
                "path:/vault/docs/alpha.md".to_string(),
                "path:/vault/docs/mike.md".to_string(),
                "path:/vault/docs/zulu.md".to_string(),
            ]
        );
    }

    #[test]
    fn transaction_file_keys_covers_source_destination_and_every_planned_path() {
        // The plan is deliberately shuffled, repeats one path, carries a
        // path that sorts before the source, and includes an issue target
        // that must stay out of the path pass. The destination sorts
        // before every other key and must still be present.
        let source = PathBuf::from("/vault/docs/zz-source.md");
        let destination = PathBuf::from("/vault/docs/aa-destination.md");
        let plan: InboundPlan = vec![
            plan_entry(
                InboundRewrite::Doc(PathBuf::from("/vault/docs/mm-inbound.md")),
                "version-inbound",
            ),
            plan_entry(
                InboundRewrite::Issue("NASK-0001".to_string()),
                "version-issue",
            ),
            plan_entry(
                InboundRewrite::PlainMarkdown(PathBuf::from("/vault/docs/bb-plain.md")),
                "version-plain",
            ),
            plan_entry(
                InboundRewrite::Doc(PathBuf::from("/vault/docs/mm-inbound.md")),
                "version-inbound",
            ),
        ];
        let keys = transaction_file_keys(&source, &destination, &plan, &[]);
        assert_eq!(
            keys,
            vec![
                "path:/vault/docs/aa-destination.md".to_string(),
                "path:/vault/docs/bb-plain.md".to_string(),
                "path:/vault/docs/mm-inbound.md".to_string(),
                "path:/vault/docs/zz-source.md".to_string(),
            ]
        );
        assert!(
            !keys.iter().any(|key| key.contains("issue:")),
            "issue-keyed targets stay out of the path pass: {keys:?}"
        );
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "ascending");
    }

    #[test]
    fn transaction_issue_keys_are_ascending_deduped_and_hold_the_issue_lock_key() {
        // The issue set carries only issue-keyed targets, ascending and
        // deduplicated, and every member is built by the same `issue_key`
        // the per-issue writer uses — so a key held for the transaction and
        // a key a writer requests are one lock file.
        let plan: InboundPlan = vec![
            plan_entry(
                InboundRewrite::Doc(PathBuf::from("/vault/docs/mm-inbound.md")),
                "version-inbound",
            ),
            plan_entry(
                InboundRewrite::Issue("NASK-0005".to_string()),
                "version-issue-five",
            ),
            plan_entry(
                InboundRewrite::PlainMarkdown(PathBuf::from("/vault/docs/bb-plain.md")),
                "version-plain",
            ),
            plan_entry(
                InboundRewrite::Issue("NASK-0002".to_string()),
                "version-issue-two",
            ),
            plan_entry(
                InboundRewrite::Issue("NASK-0005".to_string()),
                "version-issue-five",
            ),
        ];
        let keys = transaction_issue_keys(&plan, &[]);
        assert_eq!(
            keys,
            vec!["issue:NASK-0002".to_string(), "issue:NASK-0005".to_string(),]
        );
        assert_eq!(keys[0], issue_key("NASK-0002"));
        assert_eq!(keys[1], issue_key("NASK-0005"));
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]), "ascending");
        assert!(
            !keys.iter().any(|key| key.starts_with("path:")),
            "path-keyed targets stay out of the issue pass: {keys:?}"
        );
    }

    #[test]
    fn a_forward_target_joins_the_pass_its_class_owns() {
        // The moved body's re-anchored destinations are members of the pass
        // their class already owns — never a third pass, never the other
        // class's pass — and the single ordered list is the acquisition
        // order, because the acquisition loop iterates the slice it is
        // given and never sorts: the path block first, then the issue
        // block, with no `path:` key after the first `issue:` key.
        let source = PathBuf::from("/vault/docs/research/cat-src/note.md");
        let destination = PathBuf::from("/vault/docs/note-two.md");
        let plan: InboundPlan = vec![plan_entry(
            InboundRewrite::Doc(PathBuf::from("/vault/docs/mm-inbound.md")),
            "version-inbound",
        )];
        let forward = vec![
            ForwardTarget::Issue {
                uri: "../issues/open/NASK-0002-slug.md".to_string(),
                id: "NASK-0002".to_string(),
                target: "issues/open/NASK-0002-slug.md".to_string(),
                abs: PathBuf::from("/vault/issues/open/NASK-0002-slug.md"),
            },
            ForwardTarget::Path {
                uri: "third.md".to_string(),
                target: "docs/third.md".to_string(),
                abs: PathBuf::from("/vault/docs/third.md"),
            },
        ];
        let file_keys = transaction_file_keys(&source, &destination, &plan, &forward);
        assert!(
            file_keys.contains(&"path:/vault/docs/third.md".to_string()),
            "the forward path target joins the path pass: {file_keys:?}"
        );
        assert!(
            !file_keys.iter().any(|key| key.contains("issue:")),
            "the forward issue target stays out of the path pass: {file_keys:?}"
        );
        let issue_keys = transaction_issue_keys(&plan, &forward);
        assert!(
            issue_keys.contains(&"issue:NASK-0002".to_string()),
            "the forward issue target joins the issue pass: {issue_keys:?}"
        );
        assert!(
            !issue_keys.iter().any(|key| key.starts_with("path:")),
            "the forward path target stays out of the issue pass: {issue_keys:?}"
        );
        let ordered = move_transaction_keys(&source, &destination, &plan, &forward);
        let Some(first_issue) = ordered.iter().position(|key| key.starts_with("issue:")) else {
            panic!("the issue block is present: {ordered:?}");
        };
        assert!(
            ordered[first_issue..]
                .iter()
                .all(|key| key.starts_with("issue:")),
            "no `path:` key is acquired after the first `issue:` key: {ordered:?}"
        );
        let mut expected = file_keys;
        expected.extend(issue_keys);
        assert_eq!(
            ordered, expected,
            "the ordered list is the path block then the issue block"
        );
    }
}
