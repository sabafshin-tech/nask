// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Config write pipeline.
//!
//! `config set`/`unset` (and the list `--add`/`--remove` ops) run one
//! pipeline, in order:
//!
//! 1. take the config file's cross-process lock, read the file, and
//!    compare the caller's version token (CAS; a stale token rejects
//!    loudly naming the current one);
//! 2. refuse non-settable keys with actionable guidance (CFG-4/CFG-7:
//!    `tools:` and `paths:` stay file-only in v1; `version`/`prefix`
//!    are init-owned; `id_length` is rejected);
//! 3. apply the edit through the lossless YAML patcher
//!    (`yamlpath` + `yamlpatch`) — comments and untouched bytes survive;
//! 4. validate the RESULT with every loader ([`config::validate_text`],
//!    the shared seam) and reject the write when any loader finds
//!    something, so a cross-key invariant can never be half-applied;
//! 5. no-op byte stability: a value equal to the current value writes
//!    nothing and returns the same token;
//! 6. write atomically through the shared writer and return the new
//!    token.
//!
//! Both frontends (CLI `config set`/`unset`, MCP `config_set`) call
//! [`apply`] — there is no second write path.

use serde_yaml::{Mapping, Value};
use yaml_serde::Value as PatchValue;
use yamlpatch::{Op as PatchOp, Patch, apply_yaml_patches};
use yamlpath::{Component, Document, Route};

use crate::tool_filter::ToolAnnotation;
use crate::vault::Vault;
use crate::{config, edit_batch};

/// The write op a caller asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigOp {
    /// Set a scalar value (or replace it).
    Set,
    /// Remove a key (defaults resume).
    Unset,
    /// Append one item to a list-managed key.
    Add,
    /// Remove one item from a list-managed key.
    Remove,
}

impl ConfigOp {
    /// The stable display label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Unset => "unset",
            Self::Add => "add",
            Self::Remove => "remove",
        }
    }
}

/// The result of one config write (or dry run).
#[derive(Debug, Clone)]
pub struct ConfigWriteResult {
    /// The concrete key written.
    pub key: String,
    /// The op performed.
    pub op: String,
    /// Whether the candidate differs from the current bytes.
    pub changed: bool,
    /// Whether this was a dry run (nothing written).
    pub dry_run: bool,
    /// The previous value, when the key existed.
    pub old: Option<String>,
    /// The new value (the scalar or the list item), when applicable.
    pub new: Option<String>,
    /// The version token after the write (the current token for a
    /// no-op or dry run).
    pub version: String,
    /// The config file path.
    pub path: String,
}

/// Apply one config op: CAS-check, patch, validate the result, write
/// atomically, return the new token.
///
/// # Errors
///
/// [`config::ConfigError::Precondition`] (the typed fold —
/// `precondition_required` / `precondition_failed`) when the caller
/// token is absent or does not match;
/// [`config::ConfigError::Refused`] for non-settable keys;
/// [`config::ConfigError::InvalidValue`] for a non-scalar / null value;
/// [`config::ConfigError::ValidationFailed`] when the edited candidate
/// fails a loader; [`config::ConfigError::Patch`] when the lossless
/// patcher cannot express the edit; [`config::ConfigError::Io`] on lock
/// or write failure; [`config::ConfigError::UnknownKey`] for an
/// unregistered key.
pub fn apply(
    vault: &Vault,
    op: ConfigOp,
    key: &str,
    value: Option<&str>,
    expect_version: &str,
    dry_run: bool,
    annotations: &[ToolAnnotation],
) -> Result<ConfigWriteResult, config::ConfigError> {
    // The config seam's rejection classes reach the telemetry
    // counters — a typed precondition carries its bounded class; any
    // other rejection is the explicit `match_kind: "none"` outcome
    // (successes stay silent here, matching the finding's scope: the
    // error path is what the counters measure).
    let outcome = apply_inner(vault, op, key, value, expect_version, dry_run, annotations);
    match &outcome {
        Err(config::ConfigError::Precondition(precondition)) => {
            let _ =
                crate::telemetry::edit_outcome_precondition("config_set", "config", precondition);
        }
        Err(_) => {
            let _ = crate::telemetry::edit_outcome_rejected("config_set", "config");
        }
        Ok(_) => {}
    }
    outcome
}

/// The body of [`apply`] (split so the public seam can emit its one
/// bounded telemetry event around the whole call).
fn apply_inner(
    vault: &Vault,
    op: ConfigOp,
    key: &str,
    value: Option<&str>,
    expect_version: &str,
    dry_run: bool,
    annotations: &[ToolAnnotation],
) -> Result<ConfigWriteResult, config::ConfigError> {
    let path = config::config_path(vault);
    // The whole read-modify-write is one critical section across
    // processes (CLI vs MCP), keyed on the config path.
    let _lock = edit_batch::lock_target_path(vault, &path)?;
    let text = config::read_text(vault)?;
    let current = config::version_token(&text);
    // The CAS is the ONE policy seam's check — an
    // absent token is the typed `precondition_required` class; a stale
    // one is `precondition_failed` naming the config path as the
    // recovery target. Never a bespoke local variant.
    crate::mutation::check(&current, Some(expect_version), &path.display().to_string())?;

    // A retired key is refused with its retirement route, not a typo hint:
    // the operator must see why the key is gone and what to run, exactly as
    // the loader reports it. Nested children (`archive.retention.max_lines`)
    // resolve to the retired ancestor.
    if let Some(retired) = crate::archive::retired_archive_key_for(key) {
        return Err(config::ConfigError::Refused {
            op: op.as_str().to_string(),
            key: key.to_string(),
            reason: crate::archive::retired_key_message(retired),
        });
    }

    let entry = config::find_entry(key).ok_or_else(|| config::ConfigError::UnknownKey {
        key: key.to_string(),
        suggestions: config::suggestions(key),
    })?;
    refuse_unless_settable(entry, op)?;
    let segments: Vec<&str> = key.split('.').collect();

    let (candidate, new_value) = match op {
        ConfigOp::Set => {
            let raw = value.ok_or_else(|| config::ConfigError::InvalidValue {
                key: key.to_string(),
                message: "missing value".to_string(),
            })?;
            patch_set(&text, &segments, raw)?
        }
        ConfigOp::Unset => (patch_unset(&text, &segments)?, None),
        ConfigOp::Add => {
            let raw = value.ok_or_else(|| config::ConfigError::InvalidValue {
                key: key.to_string(),
                message: "missing list item".to_string(),
            })?;
            patch_list_add(&text, &segments, raw)?
        }
        ConfigOp::Remove => {
            let raw = value.ok_or_else(|| config::ConfigError::InvalidValue {
                key: key.to_string(),
                message: "missing list item".to_string(),
            })?;
            patch_list_remove(&text, &segments, raw)?
        }
    };

    let old = config::value_at_rendered(&text, &segments);
    let changed = candidate != text;
    if !changed {
        return Ok(ConfigWriteResult {
            key: key.to_string(),
            op: op.as_str().to_string(),
            changed: false,
            dry_run,
            old,
            new: new_value,
            version: current,
            path: path.display().to_string(),
        });
    }

    let findings = config::validate_text(vault, &candidate, annotations);
    if !findings.is_empty() {
        return Err(config::ConfigError::ValidationFailed { findings });
    }

    if dry_run {
        return Ok(ConfigWriteResult {
            key: key.to_string(),
            op: op.as_str().to_string(),
            changed: true,
            dry_run: true,
            old,
            new: new_value,
            version: current,
            path: path.display().to_string(),
        });
    }

    edit_batch::write_atomic(&path, &candidate)?;
    Ok(ConfigWriteResult {
        key: key.to_string(),
        op: op.as_str().to_string(),
        changed: true,
        dry_run: false,
        old,
        new: new_value,
        version: config::version_token(&candidate),
        path: path.display().to_string(),
    })
}

/// Refuse ops the row's set-ability verdict does not allow, with the
/// actionable reason (CFG-4/CFG-7 guidance).
fn refuse_unless_settable(
    entry: &config::ConfigEntry,
    op: ConfigOp,
) -> Result<(), config::ConfigError> {
    use config::ConfigSetAbility as Ability;
    let refusal = |reason: String| {
        Err(config::ConfigError::Refused {
            op: op.as_str().to_string(),
            key: entry.key.to_string(),
            reason,
        })
    };
    match (op, entry.set_ability) {
        (ConfigOp::Set, Ability::Set) | (ConfigOp::Add | ConfigOp::Remove, Ability::SetList) => {
            Ok(())
        }
        (ConfigOp::Set, Ability::SetList) => {
            refusal("list-managed key: use `--add <item>` / `--remove <item>`".to_string())
        }
        (ConfigOp::Add | ConfigOp::Remove, Ability::Set) => {
            refusal("not a list key: use a scalar value with `set`".to_string())
        }
        (_, Ability::File) => refusal(format!(
            "file-only in v1 — {}; edit .nask/nask.yaml directly, or run `nask config edit`",
            entry.effect
        )),
        (_, Ability::ReadOnly) => refusal(format!(
            "read-only — {}; edit .nask/nask.yaml directly, or run `nask config edit`",
            entry.effect
        )),
        (_, Ability::Rejected) => refusal(format!("rejected by the loaders ({})", entry.effect)),
        (_, Ability::Set | Ability::SetList) => Ok(()),
    }
}

/// Parse a patcher value from a raw scalar string (YAML scalar
/// semantics), rejecting null and non-scalars.
fn parse_scalar(raw: &str) -> Result<PatchValue, String> {
    let value: PatchValue = yaml_serde::from_str(raw).map_err(|error| error.to_string())?;
    match value {
        PatchValue::Null => Err("null is not a value; use `unset` to remove the key".to_string()),
        PatchValue::Sequence(_) | PatchValue::Mapping(_) => {
            Err("value must be a YAML scalar".to_string())
        }
        PatchValue::Tagged(_) => Err("tagged values are not supported".to_string()),
        scalar => Ok(scalar),
    }
}

/// Parse a list item value (a scalar; lists of lists are not supported).
fn parse_item(raw: &str) -> Result<PatchValue, String> {
    let value: PatchValue = yaml_serde::from_str(raw).map_err(|error| error.to_string())?;
    match value {
        PatchValue::Sequence(_) | PatchValue::Mapping(_) | PatchValue::Tagged(_) => {
            Err("list items must be YAML scalars".to_string())
        }
        scalar => Ok(scalar),
    }
}

/// Build the yamlpatch route for concrete segments.
fn route_for(segments: &[&str]) -> Route<'static> {
    Route::from(
        segments
            .iter()
            .map(|segment| Component::Key(std::borrow::Cow::Owned((*segment).to_string())))
            .collect::<Vec<_>>(),
    )
}

/// Wrap a leaf value in the missing-key mapping chain:
/// `["outer", "inner"]` + `500` → `{outer: {inner: 500}}`.
fn nested_value(segments: &[&str], leaf: PatchValue) -> PatchValue {
    segments.iter().rev().fold(leaf, |value, segment| {
        let mut mapping = yaml_serde::Mapping::new();
        mapping.insert(PatchValue::String((*segment).to_string()), value);
        PatchValue::Mapping(mapping)
    })
}

/// Remove concrete key routes from `.nask/nask.yaml`, preserving every
/// other byte (comments, ordering, and unrelated keys survive). Returns
/// the dotted routes actually removed.
///
/// The doctor's sanctioned repair for a retired key
/// ([`crate::archive::RETIRED_ARCHIVE_KEYS`]): a removed key is
/// behaviour-neutral because a retired key has no surviving reader.
///
/// Removal is LINE-oriented, not mapping-node-oriented: only the key's own
/// physical lines, the comment block attached directly above it, and its
/// nested children are dropped. A comment that follows the removed node —
/// or a blank line separating it from the next key — is not part of the
/// node and survives byte-for-byte. The candidate is parsed before it is
/// written, so a removal that would leave a dangling alias (the key
/// carried an `&anchor` another key references) refuses loudly instead of
/// producing an unloadable config.
///
/// A parent mapping left with no keys is removed whole — an empty
/// `archive:` is a null value, which no reader accepts.
///
/// # Errors
///
/// [`config::ConfigError::Config`] when the file does not parse as a
/// mapping; [`config::ConfigError::Patch`] when a route cannot be located
/// in the raw text or the patched text would not parse; [`config::ConfigError::Io`]
/// on lock or write failure.
pub(crate) fn remove_key_routes(
    vault: &Vault,
    routes: &[&[&str]],
) -> Result<Vec<String>, config::ConfigError> {
    let path = config::config_path(vault);
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let _lock = edit_batch::lock_target_path(vault, &path)?;
    let text = config::read_text(vault)?;
    let mapping = mapping_of(&text)?;
    let present: Vec<&[&str]> = routes
        .iter()
        .copied()
        .filter(|route| longest_existing_prefix(&mapping, route) == route.len())
        .collect();
    if present.is_empty() {
        return Ok(Vec::new());
    }
    // A parent mapping whose every remaining key goes is removed whole:
    // `archive:` with nothing under it is a null value no reader accepts.
    let mut removals: Vec<Vec<&str>> = Vec::new();
    let parents: std::collections::BTreeSet<&str> = present.iter().map(|route| route[0]).collect();
    for parent in parents {
        let every_child_goes = mapping
            .get(Value::String(parent.to_string()))
            .and_then(Value::as_mapping)
            .is_some_and(|children| {
                children.keys().all(|key| {
                    key.as_str().is_some_and(|name| {
                        present
                            .iter()
                            .any(|route| route.len() == 2 && route[0] == parent && route[1] == name)
                    })
                })
            });
        if every_child_goes {
            removals.push(vec![parent]);
        } else {
            for route in present.iter().filter(|route| route[0] == parent) {
                removals.push(route.to_vec());
            }
        }
    }
    removals.sort_unstable();
    removals.dedup();

    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut dropped = vec![false; lines.len()];
    for route in &removals {
        let Some(key_index) = route_line_index(&lines, route) else {
            return Err(config::ConfigError::Patch(format!(
                "cannot locate `{}` in nask.yaml; remove the key by hand",
                route.join(".")
            )));
        };
        for flag in &mut dropped[key_node_range(&lines, key_index)] {
            *flag = true;
        }
    }
    let candidate: String = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| !dropped[*index])
        .map(|(_, line)| *line)
        .collect();
    // Validate the RESULT before writing: a dangling alias is the case the
    // mapping-span patcher silently produced.
    let parses = candidate.trim().is_empty() || serde_yaml::from_str::<Mapping>(&candidate).is_ok();
    if !parses {
        return Err(config::ConfigError::Patch(format!(
            "removing {} would leave nask.yaml unparseable (a dangling alias or broken \
             indentation); remove the key by hand",
            removals
                .iter()
                .map(|route| route.join("."))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if candidate != text {
        edit_batch::write_atomic(&path, &candidate)?;
    }
    Ok(removals
        .iter()
        .map(|route| route.join("."))
        .collect::<Vec<_>>())
}

/// The indentation of one line (the count of leading spaces).
fn line_indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Whether the line carries no content (a bare newline included).
fn line_is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Whether the line is a comment line (after its indentation).
fn line_is_comment(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

/// The `(indent, key)` of a `key:` mapping line, `None` for comments,
/// blanks, list items, and anything that is not a plain mapping entry.
fn mapping_key(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if trimmed.starts_with('#') || trimmed.starts_with('-') {
        return None;
    }
    let (key, _) = trimmed.split_once(':')?;
    let key = key.trim_end();
    if key.is_empty() || key.contains(' ') {
        return None;
    }
    Some((line.len() - trimmed.len(), key))
}

/// The index of the line declaring `route` (one or two segments). A
/// two-segment route must sit at the parent block's child indentation; the
/// scan stops when the block dedents, so a same-named key elsewhere is
/// never matched.
fn route_line_index(lines: &[&str], route: &[&str]) -> Option<usize> {
    let is_key = |line: &str, key: &str, indent: usize| matches!(mapping_key(line), Some((at, name)) if at == indent && name == key);
    let [parent, rest @ ..] = route else {
        return None;
    };
    let parent_index = (0..lines.len()).find(|&index| is_key(lines[index], parent, 0))?;
    if rest.is_empty() {
        return Some(parent_index);
    }
    if rest.len() > 1 {
        return None;
    }
    let child = rest[0];
    // The block's child indentation is the first non-blank, non-comment
    // line below the parent; a top-level line here means the block is empty.
    let child_indent = lines[parent_index + 1..]
        .iter()
        .find(|line| !line_is_blank(line) && !line_is_comment(line))
        .map(|line| line_indent(line))
        .filter(|indent| *indent > 0)?;
    (parent_index + 1..lines.len()).find(|&index| {
        if line_is_blank(lines[index]) || line_is_comment(lines[index]) {
            return false;
        }
        if line_indent(lines[index]) < child_indent {
            return false;
        }
        is_key(lines[index], child, child_indent)
    })
}

/// The physical line range a key node owns: the key line, its more-indented
/// children, blank lines that sit between children, and the contiguous
/// comment block attached directly above the key (no blank line between).
/// A comment or blank line after the node is **not** included.
fn key_node_range(lines: &[&str], key_index: usize) -> std::ops::Range<usize> {
    let key_indent = line_indent(lines[key_index]);
    let mut end = key_index + 1;
    while end < lines.len() {
        let line = lines[end];
        if line_is_blank(line) {
            // A blank line belongs to the node only when a more-indented
            // line follows it before the block dedents.
            let mut look = end + 1;
            while look < lines.len() && line_is_blank(lines[look]) {
                look += 1;
            }
            if look < lines.len() && line_indent(lines[look]) > key_indent {
                end += 1;
                continue;
            }
            break;
        }
        if line_indent(line) <= key_indent {
            break;
        }
        end += 1;
    }
    let mut start = key_index;
    while start > 0
        && line_is_comment(lines[start - 1])
        && line_indent(lines[start - 1]) >= key_indent
    {
        start -= 1;
    }
    start..end
}

/// The longest existing key prefix of `segments` in a parsed mapping.
fn longest_existing_prefix(mapping: &Mapping, segments: &[&str]) -> usize {
    let mut count = 0;
    let mut current = mapping;
    for (index, segment) in segments.iter().enumerate() {
        let Some(value) = current.get(Value::String((*segment).to_string())) else {
            break;
        };
        count = index + 1;
        if index + 1 == segments.len() {
            break;
        }
        let Some(child) = value.as_mapping() else {
            break;
        };
        current = child;
    }
    count
}

/// Parse the current file into a top-level mapping (empty = empty map).
fn mapping_of(text: &str) -> Result<Mapping, config::ConfigError> {
    if text.trim().is_empty() {
        return Ok(Mapping::new());
    }
    serde_yaml::from_str::<Mapping>(text)
        .map_err(|error| config::ConfigError::Config(format!("invalid YAML: {error}")))
}

/// Build a candidate for an edit on an EMPTY config (no bytes to
/// preserve): serialize the patched mapping from scratch.
fn empty_candidate(segments: &[&str], value: PatchValue) -> Result<String, config::ConfigError> {
    let mut mapping = yaml_serde::Mapping::new();
    mapping.insert(
        PatchValue::String(segments[0].to_string()),
        nested_value(&segments[1..], value),
    );
    yaml_serde::to_string(&PatchValue::Mapping(mapping))
        .map_err(|error| config::ConfigError::Patch(error.to_string()))
}

/// `set`: replace an existing key or add it (creating missing parent
/// mappings).
fn patch_set(
    text: &str,
    segments: &[&str],
    raw: &str,
) -> Result<(String, Option<String>), config::ConfigError> {
    let value = parse_scalar(raw).map_err(|message| config::ConfigError::InvalidValue {
        key: segments.join("."),
        message,
    })?;
    if text.trim().is_empty() {
        return empty_candidate(segments, value)
            .map(|candidate| (candidate, Some(raw.to_string())));
    }
    let doc = Document::new(text).map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    let mapping = mapping_of(text)?;
    let existing = longest_existing_prefix(&mapping, segments);
    let patch = if existing == segments.len() {
        Patch {
            route: route_for(segments),
            operation: PatchOp::Replace(value),
        }
    } else {
        let missing = &segments[existing..];
        let leaf = if missing.len() == 1 {
            value
        } else {
            nested_value(&missing[1..], value)
        };
        Patch {
            route: route_for(&segments[..existing]),
            operation: PatchOp::Add {
                key: missing[0].to_string(),
                value: leaf,
            },
        }
    };
    let patched = apply_yaml_patches(&doc, &[patch])
        .map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    Ok((patched.source().to_string(), Some(raw.to_string())))
}

/// `unset`: remove a key; a missing key is a no-op.
fn patch_unset(text: &str, segments: &[&str]) -> Result<String, config::ConfigError> {
    if text.trim().is_empty() {
        return Ok(text.to_string());
    }
    let mapping = mapping_of(text)?;
    if longest_existing_prefix(&mapping, segments) != segments.len() {
        return Ok(text.to_string());
    }
    let doc = Document::new(text).map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    let patched = apply_yaml_patches(
        &doc,
        &[Patch {
            route: route_for(segments),
            operation: PatchOp::Remove,
        }],
    )
    .map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    Ok(patched.source().to_string())
}

/// The current sequence at `segments`, when the key exists.
fn current_sequence(
    mapping: &Mapping,
    segments: &[&str],
) -> Result<Option<Vec<PatchValue>>, config::ConfigError> {
    let refs: Vec<&str> = segments.to_vec();
    let Some(value) = config::value_at(mapping, &refs) else {
        return Ok(None);
    };
    let Some(items) = value.as_sequence() else {
        return Err(config::ConfigError::InvalidValue {
            key: segments.join("."),
            message: "key holds a non-list value".to_string(),
        });
    };
    let converted: Result<Vec<PatchValue>, _> = items.iter().map(yaml_serde::to_value).collect();
    converted
        .map(Some)
        .map_err(|error| config::ConfigError::Patch(error.to_string()))
}

/// `add`: append one item to a list key (creating the key/chain when
/// absent; flow sequences fall back to a sequence replace).
fn patch_list_add(
    text: &str,
    segments: &[&str],
    raw: &str,
) -> Result<(String, Option<String>), config::ConfigError> {
    let item = parse_item(raw).map_err(|message| config::ConfigError::InvalidValue {
        key: segments.join("."),
        message,
    })?;
    if text.trim().is_empty() {
        return empty_candidate(segments, PatchValue::Sequence(vec![item]))
            .map(|candidate| (candidate, Some(raw.to_string())));
    }
    let doc = Document::new(text).map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    let mapping = mapping_of(text)?;
    let existing = longest_existing_prefix(&mapping, segments);
    if existing != segments.len() {
        let missing = &segments[existing..];
        let sequence = PatchValue::Sequence(vec![item]);
        let leaf = if missing.len() == 1 {
            sequence
        } else {
            nested_value(&missing[1..], sequence)
        };
        let patched = apply_yaml_patches(
            &doc,
            &[Patch {
                route: route_for(&segments[..existing]),
                operation: PatchOp::Add {
                    key: missing[0].to_string(),
                    value: leaf,
                },
            }],
        )
        .map_err(|error| config::ConfigError::Patch(error.to_string()))?;
        return Ok((patched.source().to_string(), Some(raw.to_string())));
    }
    // The key exists: a duplicate add is a no-op (no byte churn).
    let current = current_sequence(&mapping, segments)?.unwrap_or_default();
    if current.contains(&item) {
        return Ok((text.to_string(), Some(raw.to_string())));
    }
    let mut expected = current;
    expected.push(item.clone());
    // Try a true append (preserves per-item comments); flow sequences
    // reject appends, and yamlpatch's Append FUSES an immediately
    // following comment into the appended item, so the
    // appended candidate is value-verified: accept it only when the
    // candidate's sequence is exactly `old + item`, otherwise replace
    // the sequence. Value correctness wins over comment preservation.
    let append = Patch {
        route: route_for(segments),
        operation: PatchOp::Append { value: item },
    };
    if let Ok(patched) = apply_yaml_patches(&doc, &[append]) {
        let candidate = patched.source().to_string();
        if sequence_matches(&candidate, segments, &expected) {
            return Ok((candidate, Some(raw.to_string())));
        }
    }
    let patched = apply_yaml_patches(
        &doc,
        &[Patch {
            route: route_for(segments),
            operation: PatchOp::Replace(PatchValue::Sequence(expected)),
        }],
    )
    .map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    Ok((patched.source().to_string(), Some(raw.to_string())))
}

/// Whether the candidate text's sequence at `segments` is exactly
/// `expected` — the value-verification guard for the append path
/// A fused comment (or any other unexpected shape)
/// makes the check fail and the caller falls back to a sequence replace.
fn sequence_matches(text: &str, segments: &[&str], expected: &[PatchValue]) -> bool {
    mapping_of(text)
        .ok()
        .and_then(|mapping| current_sequence(&mapping, segments).ok().flatten())
        .is_some_and(|sequence| sequence == expected)
}

/// `remove`: drop one item from a list key; the last item's removal
/// removes the key; a missing item is a no-op.
fn patch_list_remove(
    text: &str,
    segments: &[&str],
    raw: &str,
) -> Result<(String, Option<String>), config::ConfigError> {
    let item = parse_item(raw).map_err(|message| config::ConfigError::InvalidValue {
        key: segments.join("."),
        message,
    })?;
    if text.trim().is_empty() {
        return Ok((text.to_string(), Some(raw.to_string())));
    }
    let mapping = mapping_of(text)?;
    let Some(current) = current_sequence(&mapping, segments)? else {
        return Ok((text.to_string(), Some(raw.to_string())));
    };
    let Some(position) = current.iter().position(|candidate| *candidate == item) else {
        return Ok((text.to_string(), Some(raw.to_string())));
    };
    let mut next = current;
    next.remove(position);
    let doc = Document::new(text).map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    let patch = if next.is_empty() {
        Patch {
            route: route_for(segments),
            operation: PatchOp::Remove,
        }
    } else {
        Patch {
            route: route_for(segments),
            operation: PatchOp::Replace(PatchValue::Sequence(next)),
        }
    };
    let patched = apply_yaml_patches(&doc, &[patch])
        .map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    Ok((patched.source().to_string(), Some(raw.to_string())))
}
