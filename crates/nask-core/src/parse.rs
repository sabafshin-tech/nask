// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Markdown + frontmatter parsing.
//!
//! # Contract
//!
//! Every write goes through the mutation pipeline: parse → mutate the
//! frontmatter mapping → canonical re-serialize → validate → update derived
//! state. Two properties are guaranteed and tested:
//!
//! - [`Document::to_markdown`] round-trips the original text byte-for-byte
//!   when nothing changed (the raw frontmatter block is preserved verbatim).
//! - [`set_frontmatter_key`] / [`remove_frontmatter_key`] never touch body
//!   bytes — they re-serialize only the frontmatter mapping (never regex), so
//!   the body is byte-identical before and after every mutation.
//!
//! # Frontmatter
//!
//! Frontmatter is a leading `---\n…\n---` block; the closing delimiter may
//! also be `...`. A document without a leading `---` line has no frontmatter
//! and its whole text is the body. A leading `---` line without a closing
//! delimiter is a hard error ([`ParseError::MissingFrontmatterDelimiter`]):
//! a document that opens a frontmatter block must close it.
//!
//! Canonical re-serialization uses the quote-all emitter
//! (`render_canonical_frontmatter`) and preserves key order (the
//! mapping's insertion order): every string scalar is emitted
//! double-quoted, so a frontmatter value never depends on
//! engine-specific plain-scalar resolution. New keys
//! are appended after existing keys; removing the last key drops the
//! whole frontmatter block. The canonical document shape is
//! `---\n<yaml>\n---\n\n<body>` — exactly one blank line between the
//! closing fence and the body (rumdl MD071 enforces it). The
//! raw-preservation arm of [`Document::to_markdown`] keeps the original
//! block byte-for-byte, so reading a doc in either shape and writing it
//! back unchanged is always byte-stable ("write canonical, read both").
//!
//! # Markdown structure
//!
//! [`headings`] and [`section_by_path`] are built on `pulldown-cmark`'s
//! byte-offset-aware `OffsetIter`, which yields UTF-8 byte ranges per event —
//! the same offsets used for edits in later slices. [`extract_wikilinks`] is
//! a simple scanner (per spec) that handles `[[target]]` and
//! `[[target|alias]]`, trims targets and aliases, skips empty targets and
//! `\[[`-escaped occurrences, and reports byte offsets per link.
//!
//! The edit operations that mutate bodies (sections, tables, elements) live
//! in [`crate::edit_ops`] and build on the parsers here.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};
use serde_yaml::{Mapping, Value};
use thiserror::Error;

/// Errors produced by parsing and frontmatter mutation.
#[derive(Debug, Error)]
#[allow(clippy::module_name_repetitions)]
pub enum ParseError {
    /// A leading `---` line opened a frontmatter block but no closing
    /// `---` or `...` line was found before the end of the document.
    #[error("frontmatter block is missing a closing `---` or `...` delimiter")]
    MissingFrontmatterDelimiter,
    /// The frontmatter block is not valid YAML, or not a YAML mapping.
    #[error("frontmatter is not a valid YAML mapping: {0}")]
    InvalidYaml(#[from] serde_yaml::Error),
    /// A CLI/MCP-supplied frontmatter value is not valid YAML.
    #[error("value does not parse as YAML: {0} (use --string to force a string)")]
    InvalidValue(String),
    /// An I/O error occurred while reading a document.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// A heading path matched no section in the body. `root_hint` names
    /// the document's top-level headings (empty when the body has none)
    /// so the required root-anchored path form is discoverable.
    #[error("section not found: {path}{root_hint}")]
    SectionNotFound {
        /// The failing heading path, rendered like `["Section", "Sub"]`.
        path: String,
        /// Discovery hint: ` (top-level headings: A, B)` or empty when
        /// the body has no headings.
        root_hint: String,
    },
    /// A mutating section operation was called with an empty section
    /// path: the unusable default is rejected with the
    /// addressable sections named, never `section not found: []`.
    #[error(
        "a section path is required: pass at least one heading segment (addressable sections: {0})"
    )]
    EmptySectionPath(
        /// The real first-segment-addressable sections.
        String,
    ),
    /// The section named by the path contained no markdown table.
    #[error("no table found in section {section}")]
    TableNotFound {
        /// The section path that was searched.
        section: String,
    },
    /// An edit operation was invoked with invalid arguments, or its output
    /// failed validation. `op` names the operation and `message` the
    /// exact problem.
    #[error("{op}: {message}")]
    EditFailed {
        /// The operation name, e.g. `"section_add"`.
        op: &'static str,
        /// What exactly was wrong.
        message: String,
    },
    /// A writer's canonical render failed the pre-write parse gate: the
    /// refusal names the refused target and the parse error, and zero
    /// bytes were written.
    #[error("refusing to write {target}: the canonical render does not parse: {error}")]
    RefusedRender {
        /// The refused write target (an issue id or a doc path).
        target: String,
        /// The parse error on the rendered text.
        error: String,
    },
    /// A create path's canonical render parses, but re-parsing it yields
    /// a DIFFERENT frontmatter mapping (a non-scalar key cannot be
    /// rendered faithfully). The constructed mapping is the source on the
    /// create paths, so the render is refused with zero bytes — the same
    /// equality contract the frontmatter mutators enforce
    /// (`validate_frontmatter_output`).
    #[error(
        "refusing to write {target}: the canonical render is lossy — re-parsing it \
         yields a different frontmatter mapping (a non-scalar key cannot be rendered faithfully)"
    )]
    RefusedLossyRender {
        /// The refused create target (an issue id or a doc path).
        target: String,
    },
}

/// A parsed Markdown document.
///
/// [`Document::to_markdown`] reconstructs the full original text; for
/// documents that were never mutated this is byte-stable. The private
/// `raw_frontmatter` field keeps the exact source block (delimiters
/// included) so that even non-canonical YAML round-trips unchanged.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    /// Parsed frontmatter mapping, or `None` when the document has none.
    pub frontmatter: Option<Mapping>,
    /// Body text: everything after the frontmatter block.
    pub body: String,
    /// Exact frontmatter block from the source, delimiters and trailing
    /// newline included — or `None` when the document had none.
    raw_frontmatter: Option<String>,
}

impl Document {
    /// Parse a Markdown document from text.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError::MissingFrontmatterDelimiter`] when a leading
    /// `---` line has no closing delimiter, and [`ParseError::InvalidYaml`]
    /// when the frontmatter block is not a valid YAML mapping.
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let (frontmatter, end) = split_frontmatter(text)?;
        Ok(Self {
            frontmatter,
            body: text[end..].to_string(),
            raw_frontmatter: (end > 0).then(|| text[..end].to_string()),
        })
    }

    /// Parse a Markdown document from a file.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError::Io`] when the file cannot be read, plus the
    /// parsing errors of [`Document::parse`].
    pub fn parse_file(path: impl AsRef<Path>) -> Result<Self, ParseError> {
        let text = fs::read_to_string(path)?;
        Self::parse(&text)
    }

    /// Reconstruct the full Markdown text.
    ///
    /// For documents parsed without mutation this returns the original text
    /// byte-for-byte. Documents whose frontmatter mapping was replaced are
    /// re-serialized canonically from the mapping instead.
    #[must_use]
    pub fn to_markdown(&self) -> String {
        let body = &self.body;
        match (&self.frontmatter, &self.raw_frontmatter) {
            (Some(_), Some(raw)) => format!("{raw}{body}"),
            (Some(mapping), None) => render_canonical_doc(mapping, body),
            (None, _) => body.clone(),
        }
    }
}

/// Render a frontmatter mapping plus a body slice in the canonical
/// document shape: the closing fence is followed by exactly
/// one blank line (`---\n<yaml>\n---\n\n<body>`). A single leading
/// newline in `body` — the parsed body of a canonical document, whose
/// blank line the serializer now owns — is stripped so the blank is
/// never doubled; the rest of the body is preserved verbatim.
#[must_use]
fn render_canonical_doc(mapping: &Mapping, body: &str) -> String {
    let body = body.strip_prefix('\n').unwrap_or(body);
    format!("---\n{}---\n\n{body}", canonical_yaml(mapping))
}

/// Split a document into its frontmatter mapping and body.
///
/// Returns `(None, text)` when the document has no leading frontmatter block.
///
/// # Errors
///
/// See [`Document::parse`].
pub fn parse_frontmatter(text: &str) -> Result<(Option<Mapping>, &str), ParseError> {
    let (frontmatter, end) = split_frontmatter(text)?;
    Ok((frontmatter, &text[end..]))
}

/// Set (or replace) a frontmatter key, returning the mutated document text.
///
/// Only the frontmatter block changes; the body is byte-identical. New keys
/// are appended after existing keys; an existing key is replaced in place
/// with its position in the key order preserved. Documents without
/// frontmatter get a new block inserted at the top. Setting a key to its
/// current value is a no-op that returns the input unchanged.
///
/// # Errors
///
/// See [`Document::parse`], plus [`ParseError::EditFailed`] when the
/// canonical re-render cannot represent the mutated frontmatter
/// faithfully (a non-scalar key) — the rewrite is refused instead of
/// silently restructuring the entry.
pub fn set_frontmatter_key(
    text: &str,
    key: &str,
    value: impl Into<Value>,
) -> Result<String, ParseError> {
    let value = value.into();
    let key_value = Value::String(key.to_string());
    let (mut frontmatter, end) = split_frontmatter(text)?;
    if let Some(mapping) = frontmatter.as_mut() {
        if mapping.get(&key_value) == Some(&value) {
            return Ok(text.to_string());
        }
        mapping.insert(key_value, value);
        validate_frontmatter_output(
            "frontmatter_set",
            mapping,
            render_canonical_doc(mapping, &text[end..]),
        )
    } else {
        let mut mapping = Mapping::new();
        mapping.insert(key_value, value);
        validate_frontmatter_output(
            "frontmatter_set",
            &mapping,
            render_canonical_doc(&mapping, text),
        )
    }
}

/// Remove a frontmatter key, returning the mutated document text.
///
/// Only the frontmatter block changes; the body is byte-identical. Removing a
/// key that is not present (or removing on a document without frontmatter) is
/// a no-op that returns the input unchanged. Removing the last key drops the
/// frontmatter block entirely.
///
/// # Errors
///
/// See [`Document::parse`], plus [`ParseError::EditFailed`] when the
/// canonical re-render cannot represent the mutated frontmatter
/// faithfully (a non-scalar key) — the rewrite is refused instead of
/// silently restructuring the entry.
pub fn remove_frontmatter_key(text: &str, key: &str) -> Result<String, ParseError> {
    let key = Value::String(key.to_string());
    let (mut frontmatter, end) = split_frontmatter(text)?;
    let Some(mapping) = frontmatter.as_mut() else {
        return Ok(text.to_string());
    };
    // `shift_remove` (unlike the default swap-remove) preserves key order.
    if mapping.shift_remove(&key).is_none() {
        return Ok(text.to_string());
    }
    if mapping.is_empty() {
        Ok(text[end..].to_string())
    } else {
        validate_frontmatter_output(
            "frontmatter_remove",
            mapping,
            render_canonical_doc(mapping, &text[end..]),
        )
    }
}

/// Merge a mapping of keys into the frontmatter, returning the mutated
/// document text.
///
/// Each key is applied like [`set_frontmatter_key`]: an existing key is
/// replaced in place (its position in the key order preserved), a new key is
/// appended after the existing keys, and a document without frontmatter gets
/// a new block at the top. Only the frontmatter block changes; the body is
/// byte-identical. When every key already holds its target value, the input
/// is returned unchanged.
///
/// # Errors
///
/// See [`Document::parse`], plus [`ParseError::EditFailed`] when the
/// canonical re-render cannot represent the mutated frontmatter
/// faithfully (a non-scalar key) — the rewrite is refused instead of
/// silently restructuring the entry.
pub fn merge_frontmatter_keys(text: &str, keys: &Mapping) -> Result<String, ParseError> {
    let (mut frontmatter, end) = split_frontmatter(text)?;
    if let Some(mapping) = frontmatter.as_mut() {
        let mut changed = false;
        for (key, value) in keys {
            if mapping.get(key) != Some(value) {
                mapping.insert(key.clone(), value.clone());
                changed = true;
            }
        }
        if !changed {
            return Ok(text.to_string());
        }
        validate_frontmatter_output(
            "frontmatter_merge",
            mapping,
            render_canonical_doc(mapping, &text[end..]),
        )
    } else {
        let mapping = keys.clone();
        if mapping.is_empty() {
            return Ok(text.to_string());
        }
        validate_frontmatter_output(
            "frontmatter_merge",
            &mapping,
            render_canonical_doc(&mapping, text),
        )
    }
}

/// Merge a JSON object into the frontmatter, returning the mutated
/// document text.
///
/// The object is converted to a YAML mapping through `serde_yaml`'s own
/// serializer (`serde_json::Value` → `serde_yaml::Value`, no hand-rolled
/// conversion); nested JSON objects become nested YAML mappings. The merge
/// semantics are [`merge_frontmatter_keys`].
///
/// # Errors
///
/// [`ParseError::EditFailed`] when `json` is not a JSON object, plus the
/// errors of [`merge_frontmatter_keys`].
pub fn merge_frontmatter_json(text: &str, json: &serde_json::Value) -> Result<String, ParseError> {
    let yaml: Value = serde_yaml::to_value(json)?;
    let mapping = yaml.as_mapping().ok_or_else(|| ParseError::EditFailed {
        op: "frontmatter_set_json",
        message: "expected a JSON object, found a different JSON value".to_string(),
    })?;
    merge_frontmatter_keys(text, mapping)
}

/// Parse a CLI/MCP `set` value argument with YAML semantics.
///
/// The argument is parsed as YAML (flow scalars, lists, and maps), so
/// `set tags '[a, b]'` stores a list and `set count '3'` stores a number.
/// Two deliberate deviations from a bare YAML parse:
///
/// - `force_string` stores the argument verbatim as a scalar string
///   (`--string`); this is the only way to store `3` or `true` as text.
/// - A document that parses to null only because it is a comment or empty
///   (e.g. `set note '# hash'`) is stored as the string — the author
///   clearly meant text. An explicit null token (`null`, `~`, ...) stays
///   null.
///
/// # Errors
///
/// [`ParseError::InvalidValue`] when the argument does not parse as YAML
/// and `force_string` is false.
pub fn parse_frontmatter_value(arg: &str, force_string: bool) -> Result<Value, ParseError> {
    if force_string {
        return Ok(Value::String(arg.to_string()));
    }
    match serde_yaml::from_str::<Value>(arg) {
        Ok(value) if value.is_null() && !is_null_token(arg) => Ok(Value::String(arg.to_string())),
        Ok(value) => Ok(value),
        Err(error) => Err(ParseError::InvalidValue(error.to_string())),
    }
}

/// Whether an argument is an explicit YAML null token.
fn is_null_token(arg: &str) -> bool {
    matches!(arg.trim(), "" | "~" | "null" | "Null" | "NULL")
}

/// Render a frontmatter value for display (`get` / `list` / MCP results):
/// its canonical YAML serialization with the trailing newline stripped.
/// Strings that need escaping are quoted by `serde_yaml`.
#[must_use]
pub fn render_frontmatter_value(value: &Value) -> String {
    serde_yaml::to_string(value).map_or_default(|text| text.trim_end().to_string())
}

/// Validate the output of a frontmatter-mutating op: it must re-parse as a
/// document, and the reparsed frontmatter must equal the source mapping
/// exactly. This is the "parse → mutate → serialize → validate" closing
/// step of the mutation pipeline.
///
/// Parseability alone is not enough: the canonical render is lossy for an
/// entry it cannot represent (a non-scalar key), and a lossy render that
/// still parses would silently restructure the frontmatter. Both failure
/// classes are loud here, so a rejected rewrite returns no text and the
/// caller writes zero bytes.
fn validate_frontmatter_output(
    op: &'static str,
    source: &Mapping,
    output: String,
) -> Result<String, ParseError> {
    let reparsed = Document::parse(&output).map_err(|error| ParseError::EditFailed {
        op,
        message: format!("output failed to re-parse: {error}"),
    })?;
    if reparsed.frontmatter.as_ref() != Some(source) {
        return Err(ParseError::EditFailed {
            op,
            message: "refusing the rewrite: the canonical render is lossy — re-parsing it \
                      yields a different frontmatter mapping (a non-scalar key cannot be \
                      rendered faithfully)"
                .to_string(),
        });
    }
    Ok(output)
}

/// The shared pre-write render gate: a canonical render must satisfy its
/// parser BEFORE any byte lands. A render the parser refuses would
/// otherwise be written and only surface on the next read — the caller
/// sees a failure while the damaged bytes are already on disk. Refusing
/// here keeps the failure honest: a refusal writes zero bytes. The issue
/// writers run the same policy on their parser.
///
/// `parse_error` is the caller's parse attempt on the rendered text; the
/// caller owns its parser and its error type, so the seam serves the doc
/// parser and the issue parser alike. `None` passes the gate.
///
/// # Errors
///
/// [`ParseError::RefusedRender`] naming `target` and the parse error.
pub(crate) fn refuse_unparseable_render<E: std::fmt::Display>(
    target: &str,
    parse_error: Option<E>,
) -> Result<(), ParseError> {
    match parse_error {
        Some(error) => Err(ParseError::RefusedRender {
            target: target.to_string(),
            error: error.to_string(),
        }),
        None => Ok(()),
    }
}

/// The create-path render gate: the constructed frontmatter mapping is
/// the SOURCE, so its canonical render must both parse and re-parse to
/// that exact mapping. Parseability alone is not the create contract — a
/// nested non-scalar key renders a parseable but restructured entry — so
/// the create paths apply the same equality the frontmatter mutators
/// enforce ([`validate_frontmatter_output`]); the refusal is loud and
/// writes zero bytes.
///
/// `reparse` is the caller's own parse of the rendered frontmatter (the
/// doc parser and the issue frontmatter reader differ), so each caller
/// keeps ownership of its parser and its error type. `Err` is the
/// unparseable class — the same refusal [`refuse_unparseable_render`]
/// serves — and `Ok` with a different mapping is the lossy class.
///
/// # Errors
///
/// [`ParseError::RefusedRender`] naming `target` and the parse error, or
/// [`ParseError::RefusedLossyRender`] naming `target` when the reparsed
/// mapping differs from the source.
pub(crate) fn refuse_lossy_render<E: std::fmt::Display>(
    target: &str,
    source: &Mapping,
    reparse: Result<Mapping, E>,
) -> Result<(), ParseError> {
    match reparse {
        Err(error) => Err(ParseError::RefusedRender {
            target: target.to_string(),
            error: error.to_string(),
        }),
        Ok(reparsed) if reparsed != *source => Err(ParseError::RefusedLossyRender {
            target: target.to_string(),
        }),
        Ok(_) => Ok(()),
    }
}

/// Split off a leading frontmatter block, returning its raw content
/// (between the delimiters, closing delimiter excluded) and the byte
/// offset just past the closing delimiter line (its newline included),
/// or `(None, 0)` when the document has no frontmatter.
///
/// Unlike [`split_frontmatter`] this does not parse the YAML, so it
/// succeeds even for blocks that fail to parse (e.g. duplicate keys) —
/// the lint scanner runs on the raw block.
///
/// This is THE canonical raw splitter: the graph scan's
/// id/label extraction and issue hydration delegate here, so every
/// surface reads the same bytes — a leading BOM, a CRLF opener and
/// closer, and a `...` closing delimiter all parse identically.
/// Allocation-free (slice + offset return); callers keep their own YAML
/// parsing and error mapping.
pub(crate) fn split_frontmatter_raw(text: &str) -> Result<(Option<&str>, usize), ParseError> {
    // A leading UTF-8 BOM (U+FEFF) is tolerated before the frontmatter
    // opener: Windows-emitted and agent-written files carry
    // one. The BOM is preserved in the returned offsets (so the raw block
    // `text[..end]` round-trips byte-stably), while the YAML content slice
    // excludes it — the BOM is a stream marker, not content.
    let (bom_len, content) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ('\u{feff}'.len_utf8(), rest),
        None => (0, text),
    };
    let Some(rest_body) = content.strip_prefix("---") else {
        return Ok((None, 0));
    };
    let opener_len = match rest_body.as_bytes().first() {
        Some(b'\n') => 4,
        Some(b'\r') if rest_body.as_bytes().get(1) == Some(&b'\n') => 5,
        // `---` not followed by a line ending: not frontmatter.
        _ => return Ok((None, 0)),
    };
    let mut pos = opener_len;
    loop {
        let Some(nl) = content[pos..].find('\n') else {
            let line = content[pos..].trim_end_matches('\r');
            if line == "---" || line == "..." {
                return Ok((Some(&content[opener_len..pos]), bom_len + content.len()));
            }
            return Err(ParseError::MissingFrontmatterDelimiter);
        };
        let line = content[pos..pos + nl].trim_end_matches('\r');
        if line == "---" || line == "..." {
            return Ok((Some(&content[opener_len..pos]), bom_len + pos + nl + 1));
        }
        pos += nl + 1;
    }
}

fn split_frontmatter(text: &str) -> Result<(Option<Mapping>, usize), ParseError> {
    let (raw, end) = split_frontmatter_raw(text)?;
    let frontmatter = raw.map(parse_frontmatter_yaml).transpose()?;
    Ok((frontmatter, end))
}

/// Parse the YAML content of a frontmatter block into a mapping.
fn parse_frontmatter_yaml(yaml: &str) -> Result<Mapping, ParseError> {
    Ok(serde_yaml::from_str(yaml)?)
}

/// Canonically serialize a mapping in the quote-all frontmatter form,
/// preserving key order. The output always ends with a newline and never
/// contains a bare `---` or `...` line, so it is safe to embed in a
/// frontmatter block.
fn canonical_yaml(mapping: &Mapping) -> String {
    render_canonical_frontmatter(mapping)
}

/// Render a frontmatter mapping in nask's canonical YAML form
/// (quote-all): every string scalar — mapping values,
/// sequence items, and nested-map values at any depth — is emitted as a
/// double-quoted scalar. Typed scalars (numbers, bools, null) keep their
/// native form so a declared `field_type` round-trips, and mapping keys
/// keep `serde_yaml`'s own quoting decisions (they are constrained
/// names, not user prose).
///
/// Quoting is the engine-neutral representation: an unquoted scalar
/// depends on YAML-version and implementation-specific resolution
/// (timestamps, `yes`/`no`, `#`, `:`, leading specials), while a
/// double-quoted one reads identically in every YAML engine. User-entered
/// values are data — quoting is the serializer's job, never the
/// author's.
///
/// The output always ends with exactly one newline. For a mapping whose
/// keys are all scalars `parse(render(x)) == x` holds, and the render is
/// a fixed point (`render(parse(render(x))) == render(x)`): re-writing a
/// canonical document never re-quotes or double-quotes. A non-scalar key
/// is not rendered faithfully — `serde_yaml` styles it as a block that
/// the `key: value` entry shape cannot carry — so the frontmatter write
/// paths refuse such a render ([`validate_frontmatter_output`]) instead
/// of letting the entry's structure change.
#[must_use]
pub(crate) fn render_canonical_frontmatter(mapping: &Mapping) -> String {
    if mapping.is_empty() {
        // `serde_yaml`'s own empty-mapping form; the line loop emits
        // nothing for an empty mapping, so keep the explicit shape.
        return "{}\n".to_string();
    }
    let mut out = String::new();
    render_mapping(mapping, 0, &mut out);
    out
}

/// Quote a string as a YAML double-quoted scalar: backslash, double
/// quote, the C0 escapes, and every control character (plus the
/// U+2028/U+2029 line separators, outside YAML's printable set) are
/// escaped, so the scalar is single-line and re-reads byte-identically
/// in any YAML engine. Used by the canonical frontmatter emitter; the
/// `## Comments` block renderer keeps its own escape helper; a wider
/// control-char escaping offer for that renderer is deliberately not
/// implemented here.
#[must_use]
pub(crate) fn quote_yaml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if is_break_or_control(c) => {
                let code = c as u32;
                if code <= 0xFF {
                    let _ = write!(out, "\\x{code:02X}");
                } else {
                    let _ = write!(out, "\\u{code:04X}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Whether a character must not be emitted raw: the control characters,
/// plus U+2028/U+2029 — YAML 1.1 breaks with no dedicated escape in this
/// emitter, which the scanner would otherwise read as line breaks splitting
/// the scalar (`serde_yaml`'s own styling leaves both raw). The one
/// predicate keeps [`quote_yaml_string`] and [`render_key`]'s escaping
/// consistent: a character escaped in a value is escaped in a key.
const fn is_break_or_control(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}')
}

/// Render a scalar value: strings quote (the policy), typed scalars keep
/// their native YAML form. Empty mappings/sequences fall through to
/// `serde_yaml` for its `{}` / `[]` flow shapes; tagged values delegate
/// wholesale (they carry a user tag whose scalar styling is the tag's).
fn render_scalar(value: &Value) -> String {
    match value {
        Value::String(text) => quote_yaml_string(text),
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        other => serde_yaml::to_string(other)
            .ok()
            .map_or_default(|text| text.trim_end().to_string()),
    }
}

/// Render a mapping entry key: `serde_yaml`'s own scalar styling (plain
/// when safe, single-quoted when not). A key carrying a break or control
/// character falls back to the escaped double-quoted scalar — the same
/// escape surface the string values use ([`quote_yaml_string`]) — because
/// `serde_yaml`'s own styling leaves U+2028/U+2029 raw and the scanner
/// reads them as line breaks: the `key:` entry would not re-parse.
///
/// A non-scalar key rides `serde_yaml`'s own emission; when that emission
/// is a block (or fails outright) it cannot ride the `key: value` line
/// shape, and the rewrite gate refuses the resulting lossy render.
fn render_key(key: &Value) -> String {
    if let Value::String(text) = key {
        if text.chars().any(is_break_or_control) {
            return quote_yaml_string(text);
        }
        return serde_yaml::to_string(key).ok().map_or_else(
            || quote_yaml_string(text),
            |text| text.trim_end().to_string(),
        );
    }
    serde_yaml::to_string(key)
        .ok()
        .map_or_default(|text| text.trim_end().to_string())
}

/// Write the indentation for a mapping/sequence line.
fn write_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

/// Render one mapping's entries at `indent`. A non-empty nested mapping
/// indents two further; a non-empty sequence sits at the KEY's own
/// indentation (the `serde_yaml` block-sequence shape the vault already
/// carries).
fn render_mapping(mapping: &Mapping, indent: usize, out: &mut String) {
    for (key, value) in mapping {
        write_indent(out, indent);
        out.push_str(&render_key(key));
        out.push(':');
        render_mapping_value(value, indent, out);
    }
}

/// Render a mapping entry's value after its `key:` prefix: nested
/// structures take a newline + the block body; scalars ride the same
/// line.
fn render_mapping_value(value: &Value, indent: usize, out: &mut String) {
    match value {
        Value::Mapping(nested) if !nested.is_empty() => {
            out.push('\n');
            render_mapping(nested, indent + 2, out);
        }
        Value::Sequence(items) if !items.is_empty() => {
            out.push('\n');
            render_sequence(items, indent, out);
        }
        other => {
            out.push(' ');
            out.push_str(&render_scalar(other));
            out.push('\n');
        }
    }
}

/// Render a block sequence whose dash lines start at `indent`. Mapping
/// items start their first key on the dash line and align the rest at
/// `indent + 2`; nested sequences nest `- ` markers the same way.
fn render_sequence(items: &[Value], indent: usize, out: &mut String) {
    for item in items {
        write_indent(out, indent);
        out.push_str("- ");
        render_sequence_item(item, indent + 2, out);
    }
}

/// Render one sequence item. `indent` is the item's continuation indent
/// (the dash indent + 2) — where a mapping item's second key or a
/// nested sequence's continuation marker aligns.
fn render_sequence_item(item: &Value, indent: usize, out: &mut String) {
    match item {
        Value::Mapping(nested) if !nested.is_empty() => {
            let mut first = true;
            for (key, value) in nested {
                if first {
                    first = false;
                } else {
                    write_indent(out, indent);
                }
                out.push_str(&render_key(key));
                out.push(':');
                render_mapping_value(value, indent, out);
            }
        }
        Value::Sequence(inner) if !inner.is_empty() => {
            let mut first = true;
            for nested in inner {
                if first {
                    first = false;
                } else {
                    write_indent(out, indent);
                }
                out.push_str("- ");
                render_sequence_item(nested, indent + 2, out);
            }
        }
        other => {
            out.push_str(&render_scalar(other));
            out.push('\n');
        }
    }
}

/// A frontmatter YAML-syntax lint finding from the raw-text scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontmatterLint {
    /// What kind of problem was found.
    pub kind: FrontmatterLintKind,
    /// 1-based line in the document.
    pub line: usize,
    /// The offending key or scalar token, as written.
    pub text: String,
}

/// The kind of a [`FrontmatterLint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontmatterLintKind {
    /// The same key appears twice in the same mapping.
    DuplicateKey,
    /// A bare scalar that YAML 1.1 parses as a bool (`yes`/`no`/`on`/
    /// `off`) or as null (`null`/`~`), written unquoted.
    AmbiguousScalar,
    /// An unquoted mapping key that parses as a number, bool, or null.
    NonStringKey,
}

/// Scan the raw frontmatter block of a document for YAML-syntax problems:
/// duplicate mapping keys, ambiguous bare scalars (YAML-1.1 bool/null words
/// written unquoted), and non-string mapping keys.
///
/// The scan runs on the raw block text, so it fires even when the mapping
/// itself fails to parse — duplicate keys make `serde_yaml` reject the whole
/// document. It is line-based (there is no public YAML event stream):
/// nesting is tracked by indentation, sequence items by their dash lines,
/// and block scalars (`|`, `>`) by chomping indicators, so literal content
/// is never inspected. Quoted scalars and flow collections are never
/// flagged; multi-line flow collections and `?` complex keys are not
/// inspected at all — a documented limitation of a lint heuristic. Line
/// numbers are 1-based positions in the document.
#[must_use]
pub fn frontmatter_lints(text: &str) -> Vec<FrontmatterLint> {
    let Ok((Some(block), _)) = split_frontmatter_raw(text) else {
        return Vec::new();
    };
    let mut lints = Vec::new();
    let mut seen: std::collections::HashSet<(Vec<String>, String)> =
        std::collections::HashSet::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut block_indent: Option<usize> = None;
    for (index, raw_line) in block.split('\n').enumerate() {
        let line = raw_line.trim_end_matches('\r');
        let content = line.trim_start_matches(' ');
        let indent = line.len() - content.len();
        if content.is_empty() {
            continue;
        }
        // Block-scalar content: everything at a deeper indent than the
        // opening `key: |` line (blank lines included) is literal text.
        if let Some(bound) = block_indent {
            if content.starts_with('#') || indent > bound {
                continue;
            }
            block_indent = None;
        }
        if content.starts_with('#') {
            continue;
        }
        if let Some(rest) = content.strip_prefix("- ") {
            scan_seq_item(
                &mut stack,
                &mut seen,
                &mut lints,
                &mut block_indent,
                indent,
                rest,
                index,
            );
            continue;
        }
        if content == "-" {
            // A dash-only item carries no key; start a new item context.
            pop_entries(&mut stack, indent, true);
            ensure_seq(&mut stack, indent);
            continue;
        }
        let Some((key, value)) = split_entry(content) else {
            continue; // a plain scalar line, not a mapping entry
        };
        pop_entries(&mut stack, indent, false);
        let key = key.trim_end();
        record_key(&mut seen, &mut lints, &stack, key, index);
        stack.push(Frame::Map {
            indent,
            key: key.to_string(),
        });
        if let Some(value) = value {
            inspect_value(&mut block_indent, &mut lints, indent, value, index);
        }
    }
    lints
}

/// One nesting context in the frontmatter scan: a mapping entry (key), a
/// sequence (ordinal counter), or a sequence item's implicit mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Frame {
    /// A mapping entry whose value may nest deeper lines.
    Map { indent: usize, key: String },
    /// A sequence at `indent`; `ordinal` counts its items.
    Seq { indent: usize, ordinal: usize },
    /// A sequence item's implicit mapping — the parent context of keys
    /// written after `- `.
    Item { indent: usize, fragment: String },
}

impl Frame {
    const fn indent(&self) -> usize {
        match self {
            Self::Map { indent, .. } | Self::Seq { indent, .. } | Self::Item { indent, .. } => {
                *indent
            }
        }
    }

    fn fragment(&self) -> String {
        match self {
            Self::Map { key, .. } => key.clone(),
            Self::Seq { ordinal, .. } => format!("@{ordinal}"),
            Self::Item { fragment, .. } => fragment.clone(),
        }
    }
}

/// Pop nesting frames that end at or below `indent`. Sequence items keep
/// the enclosing `Seq` frame at the same indent (it counts items), so
/// `keep_seq` is true for dash lines and false for mapping entries.
fn pop_entries(stack: &mut Vec<Frame>, indent: usize, keep_seq: bool) {
    while let Some(frame) = stack.last() {
        let keep = keep_seq
            && matches!(frame, Frame::Seq { indent: frame_indent, .. } if *frame_indent == indent);
        if keep || frame.indent() < indent {
            break;
        }
        stack.pop();
    }
}

/// Ensure the top frame is a `Seq` at `indent`, incrementing its item
/// ordinal when it already is.
fn ensure_seq(stack: &mut Vec<Frame>, indent: usize) {
    match stack.last_mut() {
        Some(Frame::Seq {
            indent: frame_indent,
            ordinal,
        }) if *frame_indent == indent => *ordinal += 1,
        _ => stack.push(Frame::Seq { indent, ordinal: 0 }),
    }
}

/// The identity path of the current nesting context: every ancestor
/// frame's fragment. Two keys with equal paths and names are duplicates.
fn frame_path(stack: &[Frame]) -> Vec<String> {
    stack.iter().map(Frame::fragment).collect()
}

/// Record a mapping key for duplicate detection, flagging it when the same
/// (path, key) pair was already seen, and flag non-string keys.
fn record_key(
    seen: &mut std::collections::HashSet<(Vec<String>, String)>,
    lints: &mut Vec<FrontmatterLint>,
    stack: &[Frame],
    key: &str,
    index: usize,
) {
    let path = frame_path(stack);
    // Quoted keys are strings by construction.
    if !key.starts_with(['\'', '"']) && classify_key(key) != Some(KeyKind::String) {
        lints.push(FrontmatterLint {
            kind: FrontmatterLintKind::NonStringKey,
            line: index + 2,
            text: key.to_string(),
        });
    }
    if !seen.insert((path, key.to_string())) {
        lints.push(FrontmatterLint {
            kind: FrontmatterLintKind::DuplicateKey,
            line: index + 2,
            text: key.to_string(),
        });
    }
}

/// Process a sequence item line (`- `): open (or advance) the sequence,
/// open the item's implicit mapping, and inspect the item's own key when
/// it is a mapping entry. Nested items on the same line (`- - a: 1`)
/// recurse.
fn scan_seq_item(
    stack: &mut Vec<Frame>,
    seen: &mut std::collections::HashSet<(Vec<String>, String)>,
    lints: &mut Vec<FrontmatterLint>,
    block_indent: &mut Option<usize>,
    indent: usize,
    rest: &str,
    index: usize,
) {
    pop_entries(stack, indent, true);
    ensure_seq(stack, indent);
    let ordinal = match stack.last() {
        Some(Frame::Seq { ordinal, .. }) => *ordinal,
        _ => return,
    };
    stack.push(Frame::Item {
        indent,
        fragment: format!("-{ordinal}"),
    });
    if let Some(rest) = rest.strip_prefix("- ") {
        // A nested sequence item on the same line; its dash sits two
        // columns deeper.
        scan_seq_item(stack, seen, lints, block_indent, indent + 2, rest, index);
        return;
    }
    let Some((key, value)) = split_entry(rest) else {
        // A plain scalar item carries no key, but its scalar itself is
        // inspected like a mapping value (`- yes` flags, `- 'yes'` does
        // not; `- |` opens a block scalar).
        inspect_value(block_indent, lints, indent, rest, index);
        return;
    };
    let key = key.trim_end();
    record_key(seen, lints, stack, key, index);
    // No Map frame per key: the Item frame just pushed is the parent of
    // the item's subsequent sibling lines.
    if let Some(value) = value {
        inspect_value(block_indent, lints, indent, value, index);
    }
}

/// Split a mapping-entry line into its key and value. A `:` ends the key
/// when followed by a space or the end of the line; colons inside quoted
/// keys (`"a: b": 1`, `'x: y': 2`) are skipped, with double-quoted
/// backslash escapes honored, so the split never cuts a quoted key at
/// the colon inside its quotes. Returns `(key, value)` with the value
/// trimmed, or `None` for non-entry lines (`: value` alone, plain
/// scalars).
fn split_entry(content: &str) -> Option<(&str, Option<&str>)> {
    let bytes = content.as_bytes();
    let mut quote: Option<u8> = None;
    let mut pos = 0;
    while pos < bytes.len() {
        let byte = bytes[pos];
        if let Some(open) = quote {
            if open == b'"' && byte == b'\\' {
                // Backslash escape inside double quotes: skip the next
                // byte too (`\"` must not close the string).
                pos += 2;
                continue;
            }
            if byte == open {
                quote = None;
            }
            pos += 1;
            continue;
        }
        match byte {
            b'\'' | b'"' => quote = Some(byte),
            b':' => {
                let after = bytes.get(pos + 1);
                if after.is_none_or(u8::is_ascii_whitespace) {
                    let key = &content[..pos];
                    if key.trim().is_empty() {
                        return None;
                    }
                    let value = content[pos + 1..].trim();
                    return Some((key, (!value.is_empty()).then_some(value)));
                }
            }
            _ => {}
        }
        pos += 1;
    }
    None
}

/// Inspect a mapping entry's value for the ambiguous-scalar lint and for
/// block-scalar tracking. `value` is the text after `key:`, already
/// trimmed of surrounding whitespace.
fn inspect_value(
    block_indent: &mut Option<usize>,
    lints: &mut Vec<FrontmatterLint>,
    indent: usize,
    value: &str,
    index: usize,
) {
    // Strip an inline comment (` #`), but only when the hash is preceded
    // by whitespace — `a#b` is part of the scalar.
    let value = match value.find(" #") {
        Some(pos) => &value[..pos],
        None => value,
    }
    .trim();
    if value.is_empty() {
        return; // `key:` alone is unambiguously null.
    }
    let Some(token) = value.split_whitespace().next() else {
        return;
    };
    if token.starts_with(['\'', '"', '[', '{']) {
        return; // quoted or flow: never ambiguous.
    }
    if token.starts_with('|') || token.starts_with('>') {
        // Block scalar: subsequent lines at a deeper indent are literal.
        *block_indent = Some(indent);
        return;
    }
    let lower = token.to_ascii_lowercase();
    if matches!(lower.as_str(), "yes" | "no" | "on" | "off" | "null" | "~") {
        lints.push(FrontmatterLint {
            kind: FrontmatterLintKind::AmbiguousScalar,
            line: index + 2,
            text: token.to_string(),
        });
    }
}

/// How an unquoted key token parses as a YAML scalar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyKind {
    /// Parses as a string — a fine mapping key.
    String,
    /// Parses as a number.
    Number,
    /// Parses as a bool.
    Bool,
    /// Parses as null.
    Null,
}

/// Classify a bare (unquoted) key token the way `serde_yaml` would: a
/// token that parses to a non-string scalar is a non-string key.
fn classify_key(key: &str) -> Option<KeyKind> {
    match serde_yaml::from_str::<Value>(key) {
        Ok(Value::Number(_)) => Some(KeyKind::Number),
        Ok(Value::Bool(_)) => Some(KeyKind::Bool),
        Ok(Value::Null) => Some(KeyKind::Null),
        Ok(Value::String(_)) => Some(KeyKind::String),
        Ok(Value::Sequence(_) | Value::Mapping(_) | Value::Tagged(_)) | Err(_) => None,
    }
}

/// A heading in the body, with its section range and nested children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    /// Heading level, `1` (h1) to `6` (h6).
    pub level: u8,
    /// Plain-text title (inline markup stripped).
    pub title: String,
    /// Byte offset of the heading line start in the body.
    pub start: usize,
    /// Byte offset where the section ends: the start of the next heading at
    /// the same or a higher level, or the end of the body.
    pub end: usize,
    /// Headings nested under this one (deeper levels, until the next
    /// same-or-higher-level heading).
    pub children: Vec<Heading>,
}

/// Build the heading tree of a body.
///
/// Section ranges include the heading line and run through the start of the
/// next same-or-higher-level heading. Heading markers inside fenced code
/// blocks are not headings. A leading YAML frontmatter block is skipped
/// pulldown-cmark parses the frontmatter's trailing `---`
/// fence as a SETEXT underline, fabricating a heading from the top YAML
/// lines (`type: doc\ntitle: T`) — on full-document text that fake heading
/// would corrupt the section tree and make `##` children of the real title
/// unaddressable. Body-only slices (no leading `---`) are parsed exactly as
/// before.
#[must_use]
pub fn headings(body: &str) -> Vec<Heading> {
    // A leading frontmatter block is never a heading. `split_frontmatter_raw`
    // is lenient: no `---` opener returns `(None, 0)`, and an unterminated
    // opener falls back to parsing the whole text (unchanged behavior for
    // pathological inputs). The parser runs over the frontmatter-stripped
    // slice, but every reported offset is shifted back by the skipped block
    // length so the returned ranges stay in FULL-TEXT coordinates (the
    // section ops splice into the original document).
    let (offset, body) = match split_frontmatter_raw(body) {
        Ok((Some(_), end)) => (end, &body[end..]),
        _ => (0, body),
    };
    // Ranges run through the end of the FULL document (the natural end of
    // the last section), so the tree builder gets the full text length.
    let full_len = body.len() + offset;
    let mut flat = Vec::new();
    let mut open: Option<(u8, usize)> = None;
    let mut title = String::new();
    for (event, range) in Parser::new(body).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                open = Some((heading_level(level), range.start + offset));
                title.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((level, start)) = open.take() {
                    flat.push((level, std::mem::take(&mut title), start));
                }
            }
            Event::Text(text) | Event::Code(text) if open.is_some() => title.push_str(&text),
            _ => {}
        }
    }
    build_heading_tree(flat, full_len)
}

/// Collapse internal whitespace and newlines to single spaces and trim
/// the ends. The single-line form used when rendering a heading for
/// backfill or a finding.
#[must_use]
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The plain text of an inline Markdown fragment, extracted through the
/// same `Text`/`Code` event pass [`headings`] applies to a heading title:
/// emphasis and link markup are stripped, inline code keeps its text.
#[must_use]
pub fn inline_plain_text(text: &str) -> String {
    let mut out = String::new();
    for event in Parser::new(text) {
        match event {
            Event::Text(text) | Event::Code(text) => out.push_str(&text),
            _ => {}
        }
    }
    out
}

/// Normalise rendered heading source for comparison: trim, collapse
/// internal whitespace and newlines to a single space, and strip inline
/// Markdown through [`inline_plain_text`]. This expects Markdown source (a
/// declaration or a heading line); a [`Heading`] title is already plain
/// text, so collapse its whitespace with [`collapse_whitespace`] instead of
/// re-parsing it as Markdown.
#[must_use]
pub fn normalize_heading_text(text: &str) -> String {
    inline_plain_text(&collapse_whitespace(text))
}

/// All headings of a body in document order (the tree from [`headings`]
/// flattened), with the same section ranges.
#[must_use]
pub fn flat_headings(body: &str) -> Vec<Heading> {
    fn walk(heading: Heading, out: &mut Vec<Heading>) {
        out.push(heading.clone());
        for child in heading.children {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    for heading in headings(body) {
        walk(heading, &mut out);
    }
    out
}

/// Find the section range for a heading path (e.g. `&["Section One", "Sub"]`).///
/// Titles are matched exactly against the plain-text heading titles. The
/// returned range includes the heading line and runs through the start of
/// the next same-or-higher-level heading.
///
/// Tolerant addressing: the strict root-anchored walk runs
/// first and wins; when it misses, a leading title segment may be
/// stripped (it addresses the doc root), and the full path may resolve
/// relative to the FIRST heading's children — so `["Summary"]` and
/// `["<Title>", "Related"]` work regardless of the title's heading
/// level.
#[must_use]
pub fn section_by_path(body: &str, path: &[&str]) -> Option<(usize, usize)> {
    let roots = headings(body);
    // 1. Strict: the canonical root-anchored walk.
    if let Some(found) = walk_heading_path(roots.clone(), path) {
        return Some(found);
    }
    // 2. Title-prefix strip: `["<Title>", ...]` where the title names the
    //    first heading (which may be a sibling-root shape).
    if let Some((first, rest)) = roots.first().zip(path.split_first())
        && rest.0 == &first.title
        && let Some(found) = walk_heading_path(headings(body), rest.1)
    {
        return Some(found);
    }
    // 3. Doc-root-relative: the path resolves from the first heading's
    //    children.
    roots
        .first()
        .and_then(|first| walk_heading_path(first.children.clone(), path))
}

/// Walk `path` down `sections`, consuming the tree: exact title matches,
/// descending into children. Returns the matched `(start, end)` range.
fn walk_heading_path(sections: Vec<Heading>, path: &[&str]) -> Option<(usize, usize)> {
    let mut sections = sections;
    let mut found = None;
    for segment in path {
        let index = sections
            .iter()
            .position(|heading| heading.title == *segment)?;
        let heading = sections.remove(index);
        found = Some((heading.start, heading.end));
        sections = heading.children;
    }
    found
}

/// Build the heading tree from flat `(level, title, start)` records; every
/// open heading ends at the next same-or-higher-level heading or
/// `body_len`.
///
/// Crate-visible so the managed-tail layer can rebuild the tree from a
/// filtered heading list ([`crate::fold::span_scoped_headings`]), which is
/// how the comments span is omitted from the document heading tree.
pub(crate) fn build_heading_tree(flat: Vec<(u8, String, usize)>, body_len: usize) -> Vec<Heading> {
    let mut roots = Vec::new();
    let mut stack: Vec<Heading> = Vec::new();
    for (level, title, start) in flat {
        // Close every open heading at the same or a deeper level: its section
        // ends where this heading starts.
        while let Some(mut finished) = stack.pop() {
            if finished.level < level {
                // An ancestor: put it back and keep it open.
                stack.push(finished);
                break;
            }
            finished.end = start;
            push_finished(&mut stack, &mut roots, finished);
        }
        stack.push(Heading {
            level,
            title,
            start,
            end: body_len,
            children: Vec::new(),
        });
    }
    while let Some(mut finished) = stack.pop() {
        finished.end = body_len;
        push_finished(&mut stack, &mut roots, finished);
    }
    roots
}

/// Attach a finished heading to its parent, or to the roots when it has none.
fn push_finished(stack: &mut [Heading], roots: &mut Vec<Heading>, heading: Heading) {
    match stack.last_mut() {
        Some(parent) => parent.children.push(heading),
        None => roots.push(heading),
    }
}

/// Convert a pulldown-cmark heading level to its `1..=6` number.
const fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Return `body` text with a leading frontmatter block (delimiters
/// included) replaced by same-length whitespace, preserving byte offsets
/// and line numbers for everything after it.
///
/// Link scanners operate on rendered Markdown; a frontmatter `title:` or
/// `description:` value that happens to describe link syntax (e.g. a
/// quoted `[[PREFIX-xxxx]]` example) is metadata, not a link — the vault
/// graph extracts links from bodies only, and the lint extraction now
/// agrees. A document without a leading frontmatter block,
/// or with a malformed one (unterminated opener — reported by the
/// parser, not here), is returned unchanged.
#[must_use]
fn mask_frontmatter(text: &str) -> String {
    let Ok((Some(_), end)) = split_frontmatter_raw(text) else {
        return text.to_string();
    };
    let len = text.len();
    let mut bytes = text.as_bytes().to_vec();
    for byte in &mut bytes[..end.min(len)] {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
    // Checked by construction: masking bytes with spaces/newlines (ASCII,
    // single-byte) preserves UTF-8 validity.
    #[expect(
        clippy::expect_used,
        reason = "space-masking preserves UTF-8 by construction; an error branch would be unreachable"
    )]
    let masked = String::from_utf8(bytes).expect("space-masking preserves UTF-8");
    masked
}

/// Return `body` text with all code spans replaced by same-length
/// whitespace, preserving byte offsets for link positions: fenced and
/// indented code blocks (`Event::Start(Tag::CodeBlock)` through
/// `End(TagEnd::CodeBlock)`) and inline code spans (`Event::Code`, whose
/// range covers the whole backtick run, single- and multi-backtick
/// delimiters included). An escaped backtick is not a code-span
/// delimiter, so it opens nothing. Newlines inside code are kept so
/// line-number reporting stays accurate; every other byte becomes a
/// space.
///
/// # Panics
///
/// Never in practice: masking replaces bytes with spaces/newlines, which
/// preserves UTF-8 validity by construction (the one `expect` documents
/// this invariant).
#[must_use]
pub fn strip_code(body: &str) -> String {
    let parser = Parser::new(body).into_offset_iter();
    let mut code_ranges: Vec<(usize, usize)> = Vec::new();
    let mut block_start: Option<usize> = None;
    let mut block_end: usize = 0;

    for (event, range) in parser {
        match event {
            Event::Start(Tag::CodeBlock(_)) => {
                block_start = Some(range.start);
                block_end = range.end;
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(start) = block_start.take() {
                    block_end = block_end.max(range.end);
                    code_ranges.push((start, block_end));
                }
            }
            // Inline code span: the event range spans the whole backtick
            // run, so masking it drops literal link syntax
            // quoted in prose examples.
            Event::Code(_) => code_ranges.push((range.start, range.end)),
            _ => {
                if block_start.is_some() && range.end > block_end {
                    block_end = range.end;
                }
            }
        }
    }
    // Close any unclosed code block (malformed input).
    if let Some(start) = block_start {
        code_ranges.push((start, block_end));
    }

    let len = body.len();
    let mut bytes = body.as_bytes().to_vec();
    for (start, end) in code_ranges {
        let slice_end = end.min(len);
        for b in &mut bytes[start..slice_end] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    }
    // Checked by construction: masking bytes with spaces and newlines
    // (ASCII, single-byte) preserves UTF-8 validity.
    #[expect(
        clippy::expect_used,
        reason = "space-masking preserves UTF-8 by construction; an error branch would be unreachable"
    )]
    let masked = String::from_utf8(bytes).expect("space-masking preserves UTF-8");
    masked
}

/// Mask out HTML comment spans from a body, preserving byte positions:
/// comment bytes become spaces (newlines are kept so line-number
/// reporting stays accurate). Commented-out content — e.g. template
/// placeholder skeletons in `## Related` — is not real document content
/// and must not trip link extraction or lint rules.
///
/// The spans are the CommonMark-RECOGNIZED comment regions, taken from
/// pulldown-cmark's own event model rather than a `<!--`-anywhere byte
/// scan:
///
/// - a comment that OPENS an HTML block (opener at the start of a line,
///   after up to three spaces of indentation) masks the whole block:
///   through the line containing `-->`, or to the end of the body when
///   the comment never closes (`CommonMark` §4.6, type-2 HTML blocks);
/// - a recognized inline comment masks exactly its `<!-- ... -->`
///   token. An unclosed `<!--` in prose is literal text, not a comment
///   (`CommonMark` §6.6: a comment needs its closer in the same block, and
///   block structure takes precedence), so a stray opener does not
///   mask the remainder of the body;
/// - comments embedded in an HTML block that opened with a tag are
///   masked as the closed-comment sub-spans of their event slice — an
///   unmatched opener inside raw HTML is bounded by that slice, never
///   unbounded.
///
/// # Panics
///
/// Never in practice: masking replaces bytes with spaces, which
/// preserves UTF-8 validity by construction (the one `expect` documents
/// this invariant).
#[must_use]
pub fn strip_html_comments(body: &str) -> String {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (event, range) in Parser::new(body).into_offset_iter() {
        match event {
            // A comment that opens an HTML block: mask the block's whole
            // span (multi-line, through the closing line, or EOF).
            Event::Start(Tag::HtmlBlock) if body[range.start..].starts_with("<!--") => {
                ranges.push((range.start, range.end));
            }
            // Recognized inline comments, and comment sub-spans inside
            // other HTML blocks: mask only closed comment tokens — the
            // event slice bounds the scan.
            Event::Html(_) | Event::InlineHtml(_) => {
                closed_comment_ranges(&body[range.clone()], range.start, &mut ranges);
            }
            _ => {}
        }
    }

    let len = body.len();
    let mut bytes = body.as_bytes().to_vec();
    for (start, end) in ranges {
        let slice_end = end.min(len);
        for byte in &mut bytes[start..slice_end] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    }
    // Checked by construction: masking bytes with spaces and newlines
    // (ASCII, single-byte) preserves UTF-8 validity.
    #[expect(
        clippy::expect_used,
        reason = "space-masking preserves UTF-8 by construction; an error branch would be unreachable"
    )]
    let masked = String::from_utf8(bytes).expect("space-masking preserves UTF-8");
    masked
}

/// Push the `<!-- ... -->` sub-spans of one recognized HTML event slice,
/// relative to `offset` — closed comments only. An opener with no closer
/// in this slice is not a comment and is left alone; the caller's slice
/// is the recognized raw-HTML region, so this scan is bounded (unlike
/// the former body-wide scanner).
fn closed_comment_ranges(slice: &str, offset: usize, ranges: &mut Vec<(usize, usize)>) {
    let bytes = slice.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if &bytes[i..i + 4] == b"<!--" {
            let Some(closer) = slice[i + 4..].find("-->") else {
                return;
            };
            let end = i + 4 + closer + 3;
            ranges.push((offset + i, offset + end));
            i = end;
            continue;
        }
        i += 1;
    }
}

/// A wikilink occurrence: `[[target]]` or `[[target|alias]]`.
///
/// `target` and `alias` are whitespace-trimmed; an empty alias is `None`.
/// Links whose target is empty after trimming are not extracted at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wikilink {
    /// The link target (text before the first `|`), trimmed.
    pub target: String,
    /// The alias (text after the first `|`), trimmed — or `None` when the
    /// alias is empty or absent.
    pub alias: Option<String>,
    /// Byte offset of the opening `[[`.
    pub start: usize,
    /// Byte offset just past the closing `]]`.
    pub end: usize,
}

/// Extract wikilinks from a body.
///
/// A simple scanner: any `[[` (not escaped) up to the next `]]` becomes a
/// link. An escaped `\[[` — a `[[` preceded by an odd number of
/// backslashes — is skipped. Targets and aliases are whitespace-trimmed;
/// a link whose target is empty after trimming (e.g. `[[]]`,
/// `[[|alias]]`) is skipped, and an empty alias is reported as [`None`].
///
/// A leading frontmatter block is masked, and fenced and indented code
/// blocks, inline code spans, and HTML comments are stripped via
/// `mask_frontmatter` / [`strip_code`] / [`strip_html_comments`]
/// before scanning, so wikilinks inside YAML values, code samples, or
/// commented-out placeholder lines are not extracted. The mask governs
/// which links are found (the first unmasked `|` separates target and
/// alias); the target and alias of a found link are read from the
/// unmasked source span, so a target or alias that is (or contains) a
/// code span keeps its content. Byte offsets in returned links map to
/// the *original* body (the mask preserves positions).
#[must_use]
pub fn extract_wikilinks(source: &str) -> Vec<Wikilink> {
    let body = mask_frontmatter(source);
    let body = strip_code(&body);
    let body = strip_html_comments(&body);
    let bytes = body.as_bytes();
    let mut links = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' && bytes.get(i + 1) == Some(&b'[') {
            if preceded_by_odd_backslashes(bytes, i) {
                i += 2;
                continue;
            }
            let Some(close) = find_closing_delimiter(bytes, i + 2) else {
                i += 2;
                continue;
            };
            // The masked scan decides WHERE the target ends and the
            // alias begins (the first unmasked `|`); the field bytes
            // are read from the unmasked source span, so a target or
            // alias that is (or contains) a code span keeps its
            // content.
            let content = &body[i + 2..close];
            let (target, alias) = match content.split_once('|') {
                Some((before, _)) => {
                    let separator = i + 2 + before.len();
                    (
                        source[i + 2..separator].trim(),
                        source[separator + 1..close].trim(),
                    )
                }
                None => (source[i + 2..close].trim(), ""),
            };
            let alias = (!alias.is_empty()).then(|| alias.to_string());
            if !target.is_empty() {
                links.push(Wikilink {
                    target: target.to_string(),
                    alias,
                    start: i,
                    end: close + 2,
                });
            }
            i = close + 2;
            continue;
        }
        i += 1;
    }
    links
}

/// The byte index of the alias separator — the first unmasked `|` — of
/// the wikilink that spans `source[start..end]`, found through the same
/// masked scan [`extract_wikilinks`] uses to split a link's target and
/// alias. `None` when the link carries no separator (no alias).
#[must_use]
pub(crate) fn wikilink_alias_separator(source: &str, start: usize, end: usize) -> Option<usize> {
    let body = mask_frontmatter(source);
    let body = strip_code(&body);
    let body = strip_html_comments(&body);
    let content = body.get(start + 2..end.checked_sub(2)?)?;
    content.find('|').map(|offset| start + 2 + offset)
}

/// Whether the byte at `index` is preceded by an odd number of backslashes
/// (i.e. the `[` is escaped).
pub(crate) const fn preceded_by_odd_backslashes(bytes: &[u8], index: usize) -> bool {
    let mut backslashes = 0;
    let mut i = index;
    while i > 0 && bytes[i - 1] == b'\\' {
        backslashes += 1;
        i -= 1;
    }
    backslashes % 2 == 1
}

/// Find the byte offset of the first `]]` at or after `from`.
const fn find_closing_delimiter(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 1 < bytes.len() {
        if bytes[i] == b']' && bytes[i + 1] == b']' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// A markdown link occurrence: `[label](uri)`.
///
/// Images (`![...](...)`) and wikilinks (`[[...]]`) are not extracted.
/// `label` and `uri` are taken verbatim from the source (trimmed); a
/// title after the destination (e.g. `[x](url "title")`) is dropped, and
/// angle-bracket destinations (`[x](<url>)`) are unwrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownLink {
    /// The label text, trimmed.
    pub label: String,
    /// The link destination, trimmed.
    pub uri: String,
    /// Byte offset of the opening `[`.
    pub start: usize,
    /// Byte offset just past the closing `)`.
    pub end: usize,
}

/// Extract inline markdown links from a body.
///
/// A simple scanner: an unescaped `[` whose matching `]` is immediately
/// followed by `(` becomes a link when the destination's parentheses
/// balance. Wikilinks (`[[...]]`) and images (`![...](...)`) are
/// skipped, and an escaped `\[` is not a link start.
///
/// A leading frontmatter block is masked, and fenced and indented code
/// blocks, inline code spans, and HTML comments are stripped via
/// `mask_frontmatter` / [`strip_code`] / [`strip_html_comments`]
/// before scanning, so links inside YAML values, code samples, or
/// commented-out placeholder lines are not extracted. The mask governs
/// which links are found; the label of a found link is read from the
/// unmasked source span, so a label that is (or contains) a code span
/// keeps its content. Byte offsets in returned links map to the
/// *original* body (the mask preserves positions).
#[must_use]
pub fn extract_markdown_links(source: &str) -> Vec<MarkdownLink> {
    let body = mask_frontmatter(source);
    let body = strip_code(&body);
    let body = strip_html_comments(&body);
    let bytes = body.as_bytes();
    let mut links = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'[' || preceded_by_odd_backslashes(bytes, i) {
            i += 1;
            continue;
        }
        // A wikilink: skip the whole `[[...]]` span.
        if bytes.get(i + 1) == Some(&b'[') {
            i = find_closing_delimiter(bytes, i + 2).map_or(i + 2, |close| close + 2);
            continue;
        }
        // An image: skip its label and, when present, its destination.
        if i > 0 && bytes[i - 1] == b'!' && !preceded_by_odd_backslashes(bytes, i - 1) {
            i = match find_close_bracket(bytes, i + 1) {
                Some(close) if bytes.get(close + 1) == Some(&b'(') => {
                    find_matching_paren(bytes, close + 1).map_or(close + 1, |paren| paren + 1)
                }
                Some(close) => close + 1,
                None => i + 1,
            };
            continue;
        }
        let Some(close) = find_close_bracket(bytes, i + 1) else {
            i += 1;
            continue;
        };
        if bytes.get(close + 1) == Some(&b'(')
            && let Some(paren) = find_matching_paren(bytes, close + 1)
        {
            let label = source[i + 1..close].trim().to_string();
            let destination = &body[close + 2..paren];
            let uri = destination
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .trim()
                .trim_matches(['<', '>'])
                .to_string();
            links.push(MarkdownLink {
                label,
                uri,
                start: i,
                end: paren + 1,
            });
            i = paren + 1;
            continue;
        }
        i = close + 1;
    }
    links
}

/// Find the byte offset of the first `]` at or after `from`.
fn find_close_bracket(bytes: &[u8], from: usize) -> Option<usize> {
    (from..bytes.len()).find(|&i| bytes[i] == b']')
}

/// Find the byte offset of the `)` that closes the `(` at `from`,
/// tracking balanced parentheses inside the destination.
fn find_matching_paren(bytes: &[u8], from: usize) -> Option<usize> {
    let mut depth = 1usize;
    for (i, byte) in bytes.iter().enumerate().skip(from + 1) {
        match *byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}
