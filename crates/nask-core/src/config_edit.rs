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
    crate::mutation::check(
        &current,
        Some(expect_version),
        &crate::graph::vault_relative_path(vault, &path),
    )?;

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

/// The one register-patch op: replace a literal key's value, or remove the
/// key.
enum RegisterPatch<'a> {
    /// Declare `key` as `declared_type`.
    Set(&'a str),
    /// Remove `key`.
    Remove,
}

/// Declare one path in the `managed_paths:` register.
///
/// The register record patch is its own write class. It takes the config
/// file's cross-process lock, re-reads the file under the lock, and replaces
/// the value of one **literal** key inside the `managed_paths` mapping
/// through the block patcher, so comments, ordering and unrelated keys
/// survive; the result is validated and written atomically. The key is never
/// routed through the dotted-path splitter: every register key ends in
/// `.md`, so splitting on `.` would turn one key into several segments.
///
/// No caller version token is required — the patch cannot clobber a record
/// it did not address, and a concurrent writer serialises on the lock rather
/// than being overwritten.
///
/// # Errors
///
/// [`config::ConfigError::ValidationFailed`] when the edited candidate fails
/// a loader, [`config::ConfigError::Patch`] when the lossless patcher cannot
/// express the edit, [`config::ConfigError::InvalidValue`] for a non-scalar
/// value, and [`config::ConfigError::Io`] on lock or write failure.
pub fn set_managed_path(
    vault: &Vault,
    key: &str,
    declared_type: &str,
    annotations: &[ToolAnnotation],
) -> Result<ConfigWriteResult, config::ConfigError> {
    apply_register_patch(vault, &RegisterPatch::Set(declared_type), key, annotations)
}

/// Remove one path from the `managed_paths:` register.
///
/// The inverse of [`set_managed_path`], with the same lock, patch, validate
/// and atomic-write discipline. A key the register does not declare is a
/// no-op that reports `changed: false`; the file the entry named is never
/// touched.
///
/// # Errors
///
/// Same as [`set_managed_path`].
pub fn remove_managed_path(
    vault: &Vault,
    key: &str,
    annotations: &[ToolAnnotation],
) -> Result<ConfigWriteResult, config::ConfigError> {
    apply_register_patch(vault, &RegisterPatch::Remove, key, annotations)
}

/// Rewrite one register key to another through a single validated candidate.
///
/// Unlike [`rewrite_managed_path`], whose set-then-remove pair validates the
/// intermediate candidate (a case-only rekey would declare both case twins
/// and fail as a case-only-pair fatal), the final candidate is composed in
/// memory with the literal-key patcher (`unset` the old key, `set` the new
/// key), validated once, and written once atomically under the config lock.
/// Keys never travel through the dotted-path splitter.
///
/// No caller version token is required — the patch cannot clobber a record
/// it did not address, and a concurrent writer serialises on the lock rather
/// than being overwritten.
///
/// # Errors
///
/// [`config::ConfigError::ValidationFailed`] when the final candidate fails
/// a loader, [`config::ConfigError::Patch`] when the lossless patcher cannot
/// express the edit, [`config::ConfigError::InvalidValue`] for a non-scalar
/// value, and [`config::ConfigError::Io`] on lock or write failure.
pub fn rekey_managed_path(
    vault: &Vault,
    old_key: &str,
    new_key: &str,
    declared_type: &str,
    annotations: &[ToolAnnotation],
) -> Result<ConfigWriteResult, config::ConfigError> {
    let config_path = config::config_path(vault);
    let _lock = edit_batch::lock_target_path(vault, &config_path)?;
    let text = config::read_text(vault)?;
    let current = config::version_token(&text);
    let old_segments = ["managed_paths", old_key];
    let old = config::value_at_rendered(&text, &old_segments);
    if old_key == new_key {
        return Ok(ConfigWriteResult {
            key: new_key.to_string(),
            op: ConfigOp::Set.as_str().to_string(),
            changed: false,
            dry_run: false,
            old,
            new: Some(declared_type.to_string()),
            version: current,
            path: config_path.display().to_string(),
        });
    }
    let after_unset = patch_unset(&text, &old_segments)?;
    let new_segments = ["managed_paths", new_key];
    let (candidate, _) = patch_set(&after_unset, &new_segments, declared_type)?;
    if candidate == text {
        return Ok(ConfigWriteResult {
            key: new_key.to_string(),
            op: ConfigOp::Set.as_str().to_string(),
            changed: false,
            dry_run: false,
            old,
            new: Some(declared_type.to_string()),
            version: current,
            path: config_path.display().to_string(),
        });
    }
    let findings = config::validate_text(vault, &candidate, annotations);
    if !findings.is_empty() {
        return Err(config::ConfigError::ValidationFailed { findings });
    }
    edit_batch::write_atomic(&config_path, &candidate)?;
    Ok(ConfigWriteResult {
        key: new_key.to_string(),
        op: ConfigOp::Set.as_str().to_string(),
        changed: true,
        dry_run: false,
        old,
        new: Some(declared_type.to_string()),
        version: config::version_token(&candidate),
        path: config_path.display().to_string(),
    })
}

/// How far the paired register rewrite got when it stopped.
///
/// `set_applied` is the observed commit point of the new-key patch: `false`
/// when the set patch failed before writing, `true` when the set committed
/// and the old-key removal failed.
#[derive(Debug)]
pub struct RegisterRewriteStop {
    /// Whether the new key's entry committed before the failure.
    pub set_applied: bool,
    /// The patch failure that stopped the rewrite.
    pub error: config::ConfigError,
}

/// Rewrite one register key to another as the ordered pair set-then-remove
/// under ONE config-lock critical section.
///
/// The new key is declared with the source entry's declared type first; the
/// old key is removed only after the set committed. A failure at either
/// patch stops the rewrite immediately — a failed set is never followed by a
/// remove, and a failed remove leaves both entries declared. No call nests
/// another config lock: the lock is taken once here and the patches run
/// through the unlocked patch internals.
///
/// # Errors
///
/// [`RegisterRewriteStop`] carrying which patch committed and the
/// [`config::ConfigError`] that stopped the rewrite.
pub fn rewrite_managed_path(
    vault: &Vault,
    old_key: &str,
    new_key: &str,
    declared_type: &str,
    annotations: &[ToolAnnotation],
) -> Result<(), RegisterRewriteStop> {
    rewrite_managed_path_with_hook(vault, old_key, new_key, declared_type, annotations, &|| {
        Ok(())
    })
}

/// [`rewrite_managed_path`] with a test seam run under the held config lock
/// after the new key's patch committed and before the old key is removed.
///
/// # Errors
///
/// Same as [`rewrite_managed_path`]; an error from `after_set` stops before
/// the old-key removal with `set_applied: true`.
pub fn rewrite_managed_path_with_hook(
    vault: &Vault,
    old_key: &str,
    new_key: &str,
    declared_type: &str,
    annotations: &[ToolAnnotation],
    after_set: &dyn Fn() -> Result<(), config::ConfigError>,
) -> Result<(), RegisterRewriteStop> {
    let config_path = config::config_path(vault);
    let _lock =
        edit_batch::lock_target_path(vault, &config_path).map_err(|error| RegisterRewriteStop {
            set_applied: false,
            error: config::ConfigError::Io(error),
        })?;
    let text = config::read_text(vault).map_err(|error| RegisterRewriteStop {
        set_applied: false,
        error,
    })?;
    let set_segments = ["managed_paths", new_key];
    let (after_set_text, _) =
        patch_set(&text, &set_segments, declared_type).map_err(|error| RegisterRewriteStop {
            set_applied: false,
            error,
        })?;
    let findings = config::validate_text(vault, &after_set_text, annotations);
    if !findings.is_empty() {
        return Err(RegisterRewriteStop {
            set_applied: false,
            error: config::ConfigError::ValidationFailed { findings },
        });
    }
    if after_set_text != text {
        edit_batch::write_atomic(&config_path, &after_set_text).map_err(|error| {
            RegisterRewriteStop {
                set_applied: false,
                error: config::ConfigError::Io(error),
            }
        })?;
    }
    after_set().map_err(|error| RegisterRewriteStop {
        set_applied: true,
        error,
    })?;
    let remove_segments = ["managed_paths", old_key];
    let after_remove =
        patch_unset(&after_set_text, &remove_segments).map_err(|error| RegisterRewriteStop {
            set_applied: true,
            error,
        })?;
    let findings = config::validate_text(vault, &after_remove, annotations);
    if !findings.is_empty() {
        return Err(RegisterRewriteStop {
            set_applied: true,
            error: config::ConfigError::ValidationFailed { findings },
        });
    }
    if after_remove != after_set_text {
        edit_batch::write_atomic(&config_path, &after_remove).map_err(|error| {
            RegisterRewriteStop {
                set_applied: true,
                error: config::ConfigError::Io(error),
            }
        })?;
    }
    Ok(())
}

/// The lock-held register patch both register ops share.
fn apply_register_patch(
    vault: &Vault,
    patch: &RegisterPatch<'_>,
    key: &str,
    annotations: &[ToolAnnotation],
) -> Result<ConfigWriteResult, config::ConfigError> {
    let config_path = config::config_path(vault);
    let _lock = edit_batch::lock_target_path(vault, &config_path)?;
    let text = config::read_text(vault)?;
    let current = config::version_token(&text);
    // One literal key: the segments are `managed_paths` and the whole key,
    // never a dotted split of the key.
    let segments = ["managed_paths", key];
    let (candidate, new_value, old) = match patch {
        RegisterPatch::Set(declared_type) => {
            let (candidate, new) = patch_set(&text, &segments, declared_type)?;
            (candidate, new, config::value_at_rendered(&text, &segments))
        }
        RegisterPatch::Remove => (
            patch_unset(&text, &segments)?,
            None,
            config::value_at_rendered(&text, &segments),
        ),
    };
    let changed = candidate != text;
    let op = match patch {
        RegisterPatch::Set(_) => ConfigOp::Set,
        RegisterPatch::Remove => ConfigOp::Unset,
    };
    if !changed {
        return Ok(ConfigWriteResult {
            key: key.to_string(),
            op: op.as_str().to_string(),
            changed: false,
            dry_run: false,
            old,
            new: new_value,
            version: current,
            path: config_path.display().to_string(),
        });
    }
    let findings = config::validate_text(vault, &candidate, annotations);
    if !findings.is_empty() {
        return Err(config::ConfigError::ValidationFailed { findings });
    }
    edit_batch::write_atomic(&config_path, &candidate)?;
    Ok(ConfigWriteResult {
        key: key.to_string(),
        op: op.as_str().to_string(),
        changed: true,
        dry_run: false,
        old,
        new: new_value,
        version: config::version_token(&candidate),
        path: config_path.display().to_string(),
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
            refusal("list-managed key: use --add <item> / --remove <item>".to_string())
        }
        (ConfigOp::Add | ConfigOp::Remove, Ability::Set) => {
            refusal("not a list key: use a scalar value with set".to_string())
        }
        (_, Ability::File) => refusal(format!(
            "file-only in v1 — {}; edit .nask/nask.yaml directly, or run nask config edit",
            entry.effect
        )),
        (_, Ability::ReadOnly) => refusal(format!(
            "read-only — {}; edit .nask/nask.yaml directly, or run nask config edit",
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
        PatchValue::Null => Err("null is not a value; use unset to remove the key".to_string()),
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
/// Removal is **node-addressed**: [`Document::removal_span`] locates each
/// key's pair in the syntax tree, so quoting, block scoping, flow mappings,
/// anchors and nested keys are the parser's decisions, never a text scan's.
/// The writer may spell a key with an escape or as an explicit block
/// scalar, so the node is matched by each spelling the writer can produce
/// ([`locate_key_span`]); the parsed result then stays the authority on
/// what was removed. The comment policy this repair promises is applied to
/// the span's edges by [`comment_policy_span`]: a comment block attached
/// directly above a nested key goes with it, while a comment that follows
/// the node (or an indent-0 file/section header above a top-level block)
/// survives.
///
/// The patched text is parsed before it is written, and the requested
/// retired keys are re-checked afterwards: a removal that would leave a
/// dangling alias refuses loudly, and so does one that would report success
/// while a retired key survives. That class is impossible by construction,
/// not by care.
///
/// A parent mapping left with no keys is removed whole — an empty
/// `archive:` is a null value, which no reader accepts.
///
/// # Errors
///
/// [`config::ConfigError::Config`] when the file does not parse as a
/// mapping; [`config::ConfigError::Patch`] when a route cannot be located,
/// the patched text would not parse, or a requested key survives the
/// patch; [`config::ConfigError::Io`] on lock or write failure.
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
    let Some((candidate, removed)) = plan_key_removal(&text, routes)? else {
        return Ok(Vec::new());
    };
    if candidate != text {
        edit_batch::write_atomic(&path, &candidate)?;
    }
    Ok(removed)
}

/// The post-removal config text, without writing anything.
///
/// The doctor's dry run uses it to preview the same compaction the real run
/// performs. `None` when no route is present.
///
/// # Errors
///
/// Same as [`remove_key_routes`].
pub(crate) fn removal_candidate(
    vault: &Vault,
    routes: &[&[&str]],
) -> Result<Option<String>, config::ConfigError> {
    let path = config::config_path(vault);
    if !path.is_file() {
        return Ok(None);
    }
    let text = config::read_text(vault)?;
    Ok(plan_key_removal(&text, routes)?.map(|(candidate, _)| candidate))
}

/// One planned repair: the candidate text and the dotted routes it removes.
fn plan_key_removal(
    text: &str,
    routes: &[&[&str]],
) -> Result<Option<(String, Vec<String>)>, config::ConfigError> {
    let mapping = mapping_of(text)?;
    let present: Vec<&[&str]> = routes
        .iter()
        .copied()
        .filter(|route| longest_existing_prefix(&mapping, route) == route.len())
        .collect();
    if present.is_empty() {
        return Ok(None);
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

    let doc = Document::new(text).map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    let mut spans: Vec<std::ops::Range<usize>> = Vec::with_capacity(removals.len());
    for route in &removals {
        let span = locate_key_span(text, &doc, route).ok_or_else(|| {
            config::ConfigError::Patch(format!(
                "cannot locate {} in nask.yaml; remove the key by hand",
                route.join(".")
            ))
        })?;
        spans.push(comment_policy_span(text, span));
    }
    // Overlapping requested spans merge into their union: every node they
    // name is being removed, so a shared comment line (a deeper comment
    // inside one block that also reads as the next key's attached comment)
    // is removed once with them.
    spans.sort_unstable_by_key(|span| span.start);
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(spans.len());
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start < last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    let mut candidate = text.to_string();
    for span in merged.iter().rev() {
        candidate.replace_range(span.clone(), "");
    }

    // Validate the RESULT before writing: a dangling alias is the case a
    // bare span splice silently produces.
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

    // POST-CHECK: every requested retiree must be gone from the parsed
    // candidate. This is what makes a false success impossible: whichever
    // textual form the key used, a repair that leaves it behind refuses.
    let candidate_mapping = mapping_of(&candidate)?;
    let mut surviving: Vec<String> = crate::archive::retired_archive_keys(&candidate)
        .into_iter()
        .filter(|retired| {
            removals
                .iter()
                .any(|route| route.len() == 2 && route[0] == "archive" && route[1] == retired.key)
        })
        .map(|retired| format!("archive.{}", retired.key))
        .collect();
    surviving.extend(
        removals
            .iter()
            .filter(|route| longest_existing_prefix(&candidate_mapping, route) == route.len())
            .map(|route| route.join(".")),
    );
    surviving.sort_unstable();
    surviving.dedup();
    if !surviving.is_empty() {
        return Err(config::ConfigError::Patch(format!(
            "removing the retired keys did not take effect ({} survives); remove the key by \
             hand",
            surviving.join(", ")
        )));
    }
    Ok(Some((
        candidate,
        removals.iter().map(|route| route.join(".")).collect(),
    )))
}

/// The span of the mapping pair `route` names, in whichever spelling the
/// document carries it.
///
/// The parser matches a key against its scalar's source text, so a key the
/// writer emitted with an escape (`"BOM\uFEFFB.md"`) or as an explicit block
/// scalar (`? |-`) is not reachable by the key's own value. Every spelling
/// the writer can produce is tried in turn, and the caller's post-check
/// re-reads the parsed result, so a spelling that resolves the wrong pair
/// refuses loudly instead of splicing it.
fn locate_key_span(text: &str, doc: &Document, route: &[&str]) -> Option<std::ops::Range<usize>> {
    let leaf = *route.last()?;
    let indent = parent_indent(text, doc, route);
    key_spellings(leaf, indent)
        .into_iter()
        .find_map(|spelling| {
            let mut segments: Vec<&str> = route.to_vec();
            *segments.last_mut()? = spelling.as_str();
            doc.removal_span(&route_for(&segments)).ok()
        })
}

/// The spellings a key can carry in the document, most likely first: the
/// value itself, the emitter's quoted inner text, and the emitter's
/// explicit block scalar at the parent's indentation.
fn key_spellings(key: &str, indent: Option<usize>) -> Vec<String> {
    let mut spellings = vec![key.to_string()];
    if let Ok(rendered) = rendered_key(key) {
        let inner = rendered
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .or_else(|| {
                rendered
                    .strip_prefix('\'')
                    .and_then(|rest| rest.strip_suffix('\''))
            })
            .unwrap_or(rendered.as_str());
        if inner != key {
            spellings.push(inner.to_string());
        }
    }
    if let Some(block) = indent.and_then(|indent| block_scalar_spelling(key, indent)) {
        spellings.push(block);
    }
    spellings
}

/// The explicit block scalar the emitter writes for a key its mapping is
/// created with, re-indented under the parent pair.
///
/// Only the key's own text is used; the placeholder value is there because
/// a mapping is what the emitter renders.
fn block_scalar_spelling(key: &str, indent: usize) -> Option<String> {
    let mut mapping = yaml_serde::Mapping::new();
    mapping.insert(
        PatchValue::String(key.to_string()),
        PatchValue::String("raw".to_string()),
    );
    let rendered = yaml_serde::to_string(&PatchValue::Mapping(mapping)).ok()?;
    let scalar = rendered.strip_prefix("? ")?.split_once("\n: ")?.0;
    // The emitter anchors the pair at column 0; in the document the pair
    // sits two columns under its parent and the scalar's own content two
    // further.
    let pad = " ".repeat(indent + 2);
    let mut spelling = String::new();
    for (position, line) in scalar.lines().enumerate() {
        if position > 0 {
            spelling.push('\n');
            spelling.push_str(&pad);
        }
        spelling.push_str(line);
    }
    Some(spelling)
}

/// The indentation the document gives the mapping pair that holds `route`'s
/// last segment; zero for a top-level key, and `None` when the parent pair
/// cannot be located (the block-scalar spelling is then not derived at all).
fn parent_indent(text: &str, doc: &Document, route: &[&str]) -> Option<usize> {
    let (_, parents) = route.split_last()?;
    if parents.is_empty() {
        return Some(0);
    }
    doc.removal_span(&route_for(parents)).ok().map(|span| {
        text[span.start..]
            .chars()
            .take_while(|character| *character == ' ')
            .count()
    })
}

/// Apply the repair's comment policy to a parser-derived removal span.
///
/// `yamlpath` spans a block node from its key's line through the end of its
/// last line, attributing the comment lines that follow the node to the
/// node. This repair promises those lines survive, so they are trimmed back
/// out when they sit at or above the key's indentation (a deeper comment is
/// inside the block and goes with it). The start is then extended over the
/// contiguous comment block directly above the key — except an indent-0
/// comment, which is a file or section header and survives a top-level
/// block removal.
fn comment_policy_span(text: &str, span: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let mut start = span.start;
    let mut end = span.end;
    // A flow-collection span starts mid-line; leave its bytes alone.
    if start != 0 && text.as_bytes()[start - 1] != b'\n' {
        return span;
    }
    let key_indent = line_indent(&text[start..line_end(text, start)]);
    // Trailing comment lines belong to the following content unless they
    // are indented inside the removed block.
    while end > start {
        let last_start = line_start(text, end - 1);
        if last_start < start {
            break;
        }
        let line = text[last_start..end].trim_end_matches(['\r', '\n']);
        if !line_is_comment(line) || line_indent(line) > key_indent {
            break;
        }
        end = last_start;
    }
    // Attached leading comments go with a nested key; an indent-0 comment
    // is a file or section header and survives.
    while start > 0 {
        let previous_start = line_start(text, start - 1);
        let line = text[previous_start..start].trim_end_matches(['\r', '\n']);
        let indent = line_indent(line);
        if !line_is_comment(line) || indent == 0 || indent < key_indent {
            break;
        }
        start = previous_start;
    }
    start..end
}

/// The indentation of one line (the count of leading spaces).
fn line_indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Whether the line is a comment line (after its indentation).
fn line_is_comment(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

/// The start offset of the line containing `offset`.
fn line_start(text: &str, offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    text[..offset].rfind('\n').map_or(0, |index| index + 1)
}

/// The end offset (after the newline, when present) of the line containing
/// `offset`.
fn line_end(text: &str, offset: usize) -> usize {
    text[offset..]
        .find('\n')
        .map_or(text.len(), |index| offset + index + 1)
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
                key: rendered_key(missing[0])?,
                value: leaf,
            },
        }
    };
    let patched = apply_yaml_patches(&doc, &[patch])
        .map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    Ok((patched.source().to_string(), Some(raw.to_string())))
}

/// The key as the block-mapping addition writes it.
///
/// The patcher writes an added key verbatim, so a key that is not a plain
/// YAML scalar is rendered as a quoted scalar first: `NOTE #2.md: raw` would
/// otherwise read as the key `NOTE` plus a comment. A key the YAML emitter
/// renders as itself needs no quoting and keeps its bytes; a quoted scalar
/// the emitter folds across lines falls back to the JSON spelling, which is
/// one line and a valid YAML scalar.
fn rendered_key(key: &str) -> Result<String, config::ConfigError> {
    let plain = yaml_serde::to_string(&PatchValue::String(key.to_string()))
        .map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    let plain = plain.trim_end();
    if plain == key {
        return Ok(key.to_string());
    }
    if !plain.contains('\n') {
        return Ok(plain.to_string());
    }
    serde_json::to_string(key).map_err(|error| config::ConfigError::Patch(error.to_string()))
}

/// `unset`: remove a key; a missing key is a no-op.
///
/// The removal is the shared node-addressed one ([`plan_key_removal`]), so
/// `config unset` and the register removal run one algorithm. An empty file
/// and a key the file does not declare are byte-stable no-ops.
fn patch_unset(text: &str, segments: &[&str]) -> Result<String, config::ConfigError> {
    if text.trim().is_empty() {
        return Ok(text.to_string());
    }
    let routes: [&[&str]; 1] = [segments];
    Ok(plan_key_removal(text, &routes)?
        .map_or_else(|| text.to_string(), |(candidate, _removed)| candidate))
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
    if next.is_empty() {
        // Removing the last item is a key removal, so it takes the shared
        // node-addressed seam: the key's node goes with the comment policy
        // the seam applies, and a mapping left with no keys is removed
        // whole.
        return Ok((patch_unset(text, segments)?, Some(raw.to_string())));
    }
    let doc = Document::new(text).map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    let patched = apply_yaml_patches(
        &doc,
        &[Patch {
            route: route_for(segments),
            operation: PatchOp::Replace(PatchValue::Sequence(next)),
        }],
    )
    .map_err(|error| config::ConfigError::Patch(error.to_string()))?;
    Ok((patched.source().to_string(), Some(raw.to_string())))
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests exercise failure paths")]

    use super::*;

    /// The one removal algorithm locates a key in every spelling the writer
    /// can produce: the plain value, the quoted-but-unescaped form, the
    /// escaped form a later entry takes, and the explicit block scalar the
    /// first entry takes.
    #[test]
    fn unset_locates_a_key_in_every_writer_spelling() {
        let forms = [
            (
                "plain",
                "managed_paths:\n  PLAIN.md: raw\n  KEEP.md: raw\n",
                "PLAIN.md",
            ),
            (
                "single-quoted",
                "managed_paths:\n  'NOTE #2.md': raw\n  KEEP.md: raw\n",
                "NOTE #2.md",
            ),
            (
                "escaped",
                "managed_paths:\n  \"BOM\\uFEFFB.md\": raw\n  KEEP.md: raw\n",
                "BOM\u{feff}B.md",
            ),
            (
                "block scalar",
                "managed_paths:\n  ? |-\n    NEW\n    LINE.md\n  : raw\n  KEEP.md: raw\n",
                "NEW\nLINE.md",
            ),
        ];
        for (label, text, key) in forms {
            let candidate = patch_unset(text, &["managed_paths", key])
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(
                candidate, "managed_paths:\n  KEEP.md: raw\n",
                "{label}: only the named key goes"
            );
        }
    }

    /// An empty file and a key the file does not declare are byte-stable
    /// no-ops, and the last child's removal takes the block whole.
    #[test]
    fn unset_is_a_no_op_or_compacts_the_block() {
        assert_eq!(patch_unset("", &["managed_paths", "GONE.md"]).unwrap(), "");
        let text = "managed_paths:\n  README.md: raw\n";
        assert_eq!(
            patch_unset(text, &["managed_paths", "GONE.md"]).unwrap(),
            text,
            "a missing key writes nothing"
        );
        assert_eq!(
            patch_unset(text, &["managed_paths", "README.md"]).unwrap(),
            "",
            "the last child takes the block with it"
        );
    }
}
