// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Link-form classification and canonical relative-path emission for
//! markdown document links.
//!
//! A markdown link destination is resolved by the file that contains it,
//! exactly as a previewer resolves it. This module is the single seam for
//! that reading: it strips the fragment, normalises `.` and `..` segments
//! lexically against the source directory, and asks a caller-supplied
//! resolver for the exact node. The stem and vault-root fallbacks live
//! here only as *reported* classes — the classifier explains why an
//! exact resolution failed and what the corrected source-relative form
//! is; it never makes a link resolve.
//!
//! # Contract
//!
//! - [`canonical_relative`] spells a vault-relative target path relative
//!   to the vault-relative source path: `./name.md` for a same-directory
//!   target, the minimal `../` form otherwise.
//! - [`emit`] is the writers' formatter: it canonicalises an accepted
//!   destination (a vault-root-relative `docs/...` path or the
//!   source-relative form) to the source-relative destination the write
//!   persists, preserving any fragment. External URLs pass through.
//! - [`classify`] (and [`classify_with_roots`]) reports one destination
//!   as [`LinkClassification::Canonical`], `LegacyRoot`, `LegacyStem`,
//!   [`LinkClassification::Dead`], or [`LinkClassification::NonVault`].
//!   A bare same-directory name (`b.md`) still resolves exactly — the
//!   `./` prefix is a stored-form property, not a resolution key — so it
//!   classifies canonical; the legacy root class covers the vault-root
//!   path form (`docs/family/b.md` written from another directory). The
//!   resolver pair is the graph seam: `resolve(source, candidate)`
//!   answers exact vault-relative path lookups, and
//!   `resolve_stem(stem)` answers unambiguous file-stem lookups (`None`
//!   when none or several nodes share the stem).
//! - [`corrected_relative`] (and [`corrected_relative_with_roots`]) is
//!   the message payload for the legacy classes: the canonical
//!   source-relative destination with any fragment preserved, or `None`
//!   for dead and non-vault destinations.
//!
//! Non-vault destinations are skipped without a finding: scheme URLs
//! (`https:`, `mailto:`, any `scheme:`), fragment-only anchors, absolute
//! filesystem paths, paths that escape the vault root, paths outside the
//! configured content roots and the `managed_paths:` register, and
//! non-`.md` paths.
//!
//! That non-vault predicate is explicit: without it the repository's
//! `../../../crates/...` destinations slip through the slug-prefix
//! fallback (a `schema`-stem prefix hit), while identical scratch-vault
//! destinations fire. The predicate above is what the
//! strict resolver applies; it is pinned by tests on both the classifier
//! and the lint surface.

use std::path::{Component, Path};

/// The content roots a markdown destination must stay inside: the
/// configured docs and issues trees, plus the paths the `managed_paths:`
/// register declares.
///
/// A registered file is a vault document wherever it sits — its register
/// key is its vault-relative path — so a markdown link to it is a vault
/// link, and a destination outside both trees and the register is
/// non-vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentRoots<'a> {
    /// The docs tree root (`docs` by default).
    pub docs: &'a str,
    /// The issues tree root (`issues` by default).
    pub issues: &'a str,
    /// The resolvable register keys, vault-relative and `/`-separated.
    /// Empty for a vault with no register.
    pub registered: &'a [String],
}

impl Default for ContentRoots<'_> {
    fn default() -> Self {
        Self {
            docs: "docs",
            issues: "issues",
            registered: &[],
        }
    }
}

impl<'a> ContentRoots<'a> {
    /// The configured content roots, with an empty register set.
    #[must_use]
    pub const fn new(docs: &'a str, issues: &'a str) -> Self {
        Self {
            docs,
            issues,
            registered: &[],
        }
    }

    /// The configured content roots plus the register's resolvable keys.
    #[must_use]
    pub const fn with_registered(docs: &'a str, issues: &'a str, registered: &'a [String]) -> Self {
        Self {
            docs,
            issues,
            registered,
        }
    }

    /// Whether `path` (vault-relative, `/`-separated) is a content root,
    /// sits under one, or is a register key. A root's trailing `/` is not
    /// significant.
    fn contains(self, path: &str) -> bool {
        let under_a_root = [self.docs, self.issues].iter().any(|root| {
            let root = root.trim_end_matches('/');
            !root.is_empty()
                && (path == root
                    || path
                        .strip_prefix(root)
                        .is_some_and(|rest| rest.starts_with('/')))
        });
        under_a_root || self.registered.iter().any(|key| key == path)
    }
}

/// The classified form of one markdown link destination relative to its
/// source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkClassification {
    /// The destination resolves exactly relative to the source file.
    Canonical,
    /// The destination does not resolve relative to the source file but
    /// does resolve against the vault root; [`corrected_relative`]
    /// carries the source-relative destination to write instead.
    LegacyRoot {
        /// The vault-relative node path the destination names.
        target: String,
    },
    /// The destination does not resolve as a path but its file stem
    /// matches exactly one live doc node; [`corrected_relative`] carries
    /// the source-relative destination. An ambiguous stem keeps the
    /// existing ambiguity reporting and classifies as dead here.
    LegacyStem {
        /// The vault-relative node path the stem names.
        target: String,
    },
    /// Nothing resolves: no exact path, no same-directory form, no
    /// vault-root form, and no unambiguous stem.
    Dead,
    /// The destination is outside the vault-link rules: a scheme URL, a
    /// fragment-only anchor, an absolute path, a path escaping the vault
    /// or outside the content roots, or a non-`.md` path.
    NonVault,
}

/// The canonical source-relative destination from `source_path` to
/// `target_path`: `./name.md` when both live in the same directory, the
/// minimal `../` form otherwise. Both paths are vault-relative and
/// `/`-separated.
#[must_use]
pub fn canonical_relative(source_path: &str, target_path: &str) -> String {
    let mut source_dir = segments(source_path);
    source_dir.pop();
    let target = segments(target_path);
    let common = source_dir
        .iter()
        .zip(target.iter())
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts: Vec<String> =
        std::iter::repeat_n("..".to_string(), source_dir.len() - common).collect();
    parts.extend(target[common..].iter().map(ToString::to_string));
    if common == source_dir.len() {
        parts.insert(0, ".".to_string());
    }
    parts.join("/")
}

/// The canonical source-relative destination a writer persists for an
/// accepted link target: `./name.md` for a same-directory target, the
/// minimal `../` form otherwise, with any fragment preserved.
///
/// The accepted input vocabulary is an external `http(s)://` URL (which
/// passes through unchanged) or a path that resolves: a
/// vault-root-relative path (`docs/x.md` — or its extension-less
/// spelling, `docs/x`), or the canonical source-relative form
/// (`./x.md`, `../x/y.md`). Emission is idempotent: re-emitting an
/// emitted destination is byte-identical, so a caller may compute the
/// emitted form and hand it to a seam that emits again. Inputs outside
/// the vocabulary (a doc id, a destination that lexically escapes the
/// vault) pass through unchanged — the writers validate the input
/// before emitting, so only a resolvable destination reaches this seam.
#[must_use]
pub fn emit(source_path: &str, input_target: &str) -> String {
    let trimmed = input_target.trim();
    match vault_path_of(source_path, trimmed) {
        Some(target) => format!(
            "{}{}",
            canonical_relative(source_path, &target),
            fragment_of(trimmed)
        ),
        None => trimmed.to_string(),
    }
}

/// Resolve an accepted destination to its vault-relative `.md` target
/// path: the source-relative form (`./x.md`, `../x/y.md`) resolves
/// against the source directory, and the vault-root form (`docs/x.md` —
/// or its extension-less spelling, which names the `.md` file) against
/// the vault root. `None` for a destination outside the vocabulary: a
/// scheme URL, a fragment-only or empty destination, a bare name, or a
/// destination that lexically escapes the vault. The writer validation
/// and the removal matching share this seam with [`emit`].
pub(crate) fn vault_path_of(source_path: &str, destination: &str) -> Option<String> {
    let path = path_part(destination);
    if path.is_empty() || has_scheme(path) {
        return None;
    }
    if is_source_relative(path) {
        return normalized_md_path(source_path, path);
    }
    // A bare name is neither a vault path nor a doc id the writers
    // accept as a path; leave it to the caller's resolution.
    if !path.contains('/') {
        return None;
    }
    normalized_md_path("", path).or_else(|| normalized_md_path("", &format!("{path}.md")))
}

/// Classify one markdown destination relative to its source file, using
/// the default content roots (`docs`, `issues`).
///
/// `resolve(source_path, candidate)` returns the exact live node path for
/// a vault-relative candidate — the graph seam the read side supplies.
/// `resolve_stem(stem)` returns the single doc-node path whose file stem
/// matches, or `None` when none or several match.
#[must_use]
pub fn classify(
    uri: &str,
    source_path: &str,
    resolve: impl Fn(&str, &str) -> Option<String>,
    resolve_stem: impl Fn(&str) -> Option<String>,
) -> LinkClassification {
    classify_with_roots(
        uri,
        source_path,
        ContentRoots::default(),
        resolve,
        resolve_stem,
    )
}

/// [`classify`] with configured content roots.
#[must_use]
pub fn classify_with_roots(
    uri: &str,
    source_path: &str,
    roots: ContentRoots<'_>,
    resolve: impl Fn(&str, &str) -> Option<String>,
    resolve_stem: impl Fn(&str) -> Option<String>,
) -> LinkClassification {
    let Some(normalized) = normalized_path(uri, source_path, roots) else {
        return LinkClassification::NonVault;
    };
    if resolve(source_path, &normalized).is_some() {
        return LinkClassification::Canonical;
    }
    if let Some(candidate) = lexical_normalize(Path::new(""), path_part(uri))
        && roots.contains(&candidate)
        && let Some(target) = resolve(source_path, &candidate)
    {
        return LinkClassification::LegacyRoot { target };
    }
    let stem = Path::new(&normalized)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    if !stem.is_empty()
        && let Some(target) = resolve_stem(stem)
        && roots.contains(&target)
    {
        return LinkClassification::LegacyStem { target };
    }
    LinkClassification::Dead
}

/// The corrected source-relative destination for a legacy destination —
/// the message payload the legacy reports carry — or `None` for
/// [`LinkClassification::Dead`] and [`LinkClassification::NonVault`]. A
/// fragment carried by the input is preserved; the corrected path is
/// always written relative to the source file, with the `./` prefix for
/// same-directory targets.
#[must_use]
pub fn corrected_relative(
    uri: &str,
    source_path: &str,
    resolve: impl Fn(&str, &str) -> Option<String>,
    resolve_stem: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    corrected_relative_with_roots(
        uri,
        source_path,
        ContentRoots::default(),
        resolve,
        resolve_stem,
    )
}

/// [`corrected_relative`] with configured content roots.
#[must_use]
pub fn corrected_relative_with_roots(
    uri: &str,
    source_path: &str,
    roots: ContentRoots<'_>,
    resolve: impl Fn(&str, &str) -> Option<String>,
    resolve_stem: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    match classify_with_roots(uri, source_path, roots, resolve, resolve_stem) {
        LinkClassification::LegacyRoot { target } | LinkClassification::LegacyStem { target } => {
            Some(format!(
                "{}{}",
                canonical_relative(source_path, &target),
                fragment_of(uri)
            ))
        }
        LinkClassification::Canonical | LinkClassification::Dead | LinkClassification::NonVault => {
            None
        }
    }
}

/// Steps 1-4 of the resolution algorithm: reject the trivially non-vault
/// forms, strip the fragment, normalise `.` and `..` against the source
/// directory, and require a `.md` path. `None` when the destination is
/// outside the vault-link rules (any scheme URL, a fragment-only anchor,
/// an absolute path, a non-`.md` path, or a path that lexically escapes
/// the vault root). The strict graph resolver — which resolves the
/// normalised path exactly against node paths — shares this seam.
#[must_use]
pub fn normalized_md_path(source_path: &str, uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.starts_with('#') || trimmed.starts_with('/') {
        return None;
    }
    let raw = path_part(trimmed);
    if raw.is_empty() || has_scheme(raw) {
        return None;
    }
    let source_dir = Path::new(source_path).parent().unwrap_or(Path::new(""));
    let normalized = lexical_normalize(source_dir, raw)?;
    Path::new(&normalized)
        .extension()
        .is_some_and(|ext| ext == "md")
        .then_some(normalized)
}

/// [`normalized_md_path`] gated on the configured content roots
/// (step 5 of the resolution algorithm).
fn normalized_path(uri: &str, source_path: &str, roots: ContentRoots<'_>) -> Option<String> {
    normalized_md_path(source_path, uri).filter(|path| roots.contains(path))
}

/// Normalise `path` lexically against `base` (vault-relative, no
/// filesystem access): `.` segments drop, `..` pops, and a `..` that
/// would leave the vault root yields `None`.
fn lexical_normalize(base: &Path, path: &str) -> Option<String> {
    let mut segments: Vec<&str> = Vec::new();
    let joined = base.join(path);
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                segments.pop()?;
            }
            Component::Normal(part) => segments.push(part.to_str()?),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(segments.join("/"))
}

/// The `/`-separated normal segments of a vault-relative path.
fn segments(path: &str) -> Vec<&str> {
    Path::new(path)
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect()
}

/// Whether a destination is written relative to its source file — the
/// canonical stored form (`./x.md`, `../x/y.md`) — as opposed to the
/// vault-root form (`docs/x.md`).
fn is_source_relative(path: &str) -> bool {
    path.starts_with("./") || path.starts_with("../")
}

/// The fragment-stripped path part of a destination, trimmed, with any
/// trailing `/` dropped.
fn path_part(uri: &str) -> &str {
    let trimmed = uri.trim();
    let path = match trimmed.find('#') {
        Some(index) => &trimmed[..index],
        None => trimmed,
    };
    path.trim().trim_end_matches('/')
}

/// The fragment of a destination (`#section`), or `""` when it carries
/// none.
fn fragment_of(uri: &str) -> &str {
    let trimmed = uri.trim();
    match trimmed.find('#') {
        Some(index) => &trimmed[index..],
        None => "",
    }
}

/// Whether the first path segment carries a URI scheme (`https:`,
/// `mailto:`, …) — the RFC 3986 relative-reference rule. Such
/// destinations are external and skipped.
fn has_scheme(path: &str) -> bool {
    path.split('/').next().unwrap_or_default().contains(':')
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests unwrap freely
mod tests {
    use super::*;

    /// The fixture vault paths the closure resolvers answer over.
    const NODES: &[&str] = &[
        "docs/a.md",
        "docs/b.md",
        "docs/adr/B.md",
        "docs/family/note.md",
        "docs/other/note.md",
        "docs/research/a.md",
        "docs/research/tooling/a.md",
        "docs/research/tooling/nested/b.md",
        "docs/x/y/z/deep.md",
        "issues/PREFIX-0001.md",
    ];

    /// Exact-path fixture resolver matching the graph seam's contract.
    fn resolve(_source: &str, candidate: &str) -> Option<String> {
        NODES.contains(&candidate).then(|| candidate.to_string())
    }

    /// Unambiguous-stem fixture resolver matching the graph seam's
    /// contract: `None` when none or several nodes share the stem.
    fn resolve_stem(stem: &str) -> Option<String> {
        let matches: Vec<&str> = NODES
            .iter()
            .copied()
            .filter(|path| Path::new(path).file_stem().and_then(|s| s.to_str()) == Some(stem))
            .collect();
        match matches.as_slice() {
            [only] => Some((*only).to_string()),
            _ => None,
        }
    }

    fn classify_case(uri: &str, source: &str) -> LinkClassification {
        classify(uri, source, resolve, resolve_stem)
    }

    #[test]
    fn registered_paths_join_the_content_roots() {
        // The register is the third content source: a destination naming a
        // resolvable register key is a vault link, while the same
        // destination under the default roots is not.
        const WITH_REGISTER: &[&str] = &["README.md", ".github/PULL_REQUEST_TEMPLATE.md"];
        let resolve_registered = |_source: &str, candidate: &str| {
            WITH_REGISTER
                .contains(&candidate)
                .then(|| candidate.to_string())
        };
        let registered = vec![
            "README.md".to_string(),
            ".github/PULL_REQUEST_TEMPLATE.md".to_string(),
        ];
        let roots = ContentRoots::with_registered("docs", "issues", &registered);

        assert_eq!(
            classify_with_roots(
                "../README.md",
                "docs/a.md",
                roots,
                resolve_registered,
                resolve_stem
            ),
            LinkClassification::Canonical,
            "a source-relative destination to a registered file resolves"
        );
        assert_eq!(
            classify_with_roots(
                "./.github/PULL_REQUEST_TEMPLATE.md",
                "README.md",
                roots,
                resolve_registered,
                resolve_stem
            ),
            LinkClassification::Canonical,
            "the repository-root source spells the same register key relative to itself"
        );
        assert_eq!(
            LinkClassification::NonVault,
            classify(
                "../README.md",
                "docs/a.md",
                resolve_registered,
                resolve_stem
            ),
            "without the register the same destination is outside the content roots"
        );
    }

    fn corrected_case(uri: &str, source: &str) -> Option<String> {
        corrected_relative(uri, source, resolve, resolve_stem)
    }

    /// Normalise a path lexically the way an editor resolves a relative
    /// destination (`a/./b` → `a/b`; `a/../b` → `b`).
    fn normalize_lexically(path: &Path) -> Option<String> {
        let mut segments: Vec<&str> = Vec::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    segments.pop()?;
                }
                Component::Normal(part) => segments.push(part.to_str()?),
                Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        Some(segments.join("/"))
    }

    #[test]
    fn emit_canonicalises_the_accepted_input_vocabulary() {
        // Same directory: the vault-root input becomes the `./` sibling
        // form.
        assert_eq!(emit("docs/a.md", "docs/b.md"), "./b.md");
        // A nested target keeps its own tail.
        assert_eq!(
            emit("docs/a.md", "docs/research/tooling/nested/b.md"),
            "./research/tooling/nested/b.md"
        );
        // A parent sibling climbs with the minimal `../` form.
        assert_eq!(
            emit("docs/research/tooling/a.md", "docs/adr/B.md"),
            "../../adr/B.md"
        );
        // The fragment is preserved on the canonical path.
        assert_eq!(
            emit("docs/research/tooling/a.md", "docs/a.md#top"),
            "../../a.md#top"
        );
        // External URLs pass through unchanged.
        assert_eq!(
            emit("docs/a.md", "https://example.com/x.md"),
            "https://example.com/x.md"
        );
        // An already-canonical destination emits byte-identically
        // (emission is idempotent, so the seams may re-emit freely).
        assert_eq!(
            emit("docs/research/tooling/a.md", "./nested/b.md"),
            "./nested/b.md"
        );
        assert_eq!(emit("docs/research/tooling/a.md", "../a.md"), "../a.md");
        assert_eq!(emit("docs/a.md", "./b.md"), "./b.md");
        // Padded input is trimmed.
        assert_eq!(emit("docs/a.md", "  docs/b.md  "), "./b.md");
        // The extension-less vault-root spelling names the `.md` file.
        assert_eq!(emit("docs/a.md", "docs/b"), "./b.md");
        // Non-path destinations (a doc id) pass through unchanged.
        assert_eq!(emit("docs/a.md", "NASK-aaaaaa"), "NASK-aaaaaa");
    }

    #[test]
    fn emitted_form_resolves_relative_to_the_source_file() {
        // The rule VS Code and GitHub apply: joining the destination to
        // the source file's directory normalises to the target path.
        let cases = [
            ("docs/a.md", "docs/b.md", "docs/b.md"),
            (
                "docs/research/tooling/a.md",
                "docs/research/tooling/nested/b.md",
                "docs/research/tooling/nested/b.md",
            ),
            ("docs/research/tooling/a.md", "docs/a.md", "docs/a.md"),
            ("docs/x/y/z/deep.md", "docs/a.md", "docs/a.md"),
            (
                "docs/research/tooling/a.md",
                "issues/PREFIX-0001.md",
                "issues/PREFIX-0001.md",
            ),
            (
                "docs/research/tooling/a.md",
                "docs/a.md#top",
                "docs/a.md#top",
            ),
        ];
        for (source, target, expected) in cases {
            let emitted = emit(source, target);
            let joined = Path::new(source).parent().unwrap().join(&emitted);
            assert_eq!(
                normalize_lexically(&joined),
                Some(expected.to_string()),
                "emit({source:?}, {target:?}) = {emitted:?} must resolve to {expected:?}"
            );
        }
    }

    #[test]
    fn canonical_relative_emits_dot_prefix_for_same_directory() {
        assert_eq!(canonical_relative("docs/a.md", "docs/b.md"), "./b.md");
        assert_eq!(
            canonical_relative(
                "docs/research/tooling/a.md",
                "docs/research/tooling/nested/b.md"
            ),
            "./nested/b.md"
        );
        assert_eq!(
            canonical_relative("docs/research/tooling/a.md", "docs/research/a.md"),
            "../a.md"
        );
        assert_eq!(
            canonical_relative("docs/research/tooling/a.md", "docs/adr/B.md"),
            "../../adr/B.md"
        );
        assert_eq!(
            canonical_relative("docs/x/y/z/deep.md", "docs/a.md"),
            "../../../a.md"
        );
        assert_eq!(canonical_relative("docs/a.md", "docs/a.md"), "./a.md");
    }

    #[test]
    fn canonical_relative_spells_a_registered_root_target_from_the_docs_tree() {
        // A root-level registered file is a vault node, so the moved body's
        // forward re-anchor must emit `../README.md` from `docs/a.md`.
        // `emit` cannot: a bare name is outside its accepted path
        // vocabulary, so it returns the name unchanged — which is exactly
        // why the forward pass reads the RESOLVED target and emits through
        // `canonical_relative`.
        assert_eq!(canonical_relative("docs/a.md", "README.md"), "../README.md");
        assert_eq!(
            emit("docs/a.md", "README.md"),
            "README.md",
            "the writer formatter leaves a bare name to the caller's resolution"
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one flat classification table: the cases are the contract, and splitting the array scatters the classify/corrected pairs"
    )]
    fn classify_and_corrected_table() {
        struct Case {
            name: &'static str,
            source: &'static str,
            uri: &'static str,
            expected: LinkClassification,
            corrected: Option<&'static str>,
        }
        let cases = [
            Case {
                name: "same-dir canonical",
                source: "docs/a.md",
                uri: "./b.md",
                expected: LinkClassification::Canonical,
                corrected: None,
            },
            Case {
                name: "same-dir without the dot prefix still resolves",
                source: "docs/research/tooling/a.md",
                uri: "nested/b.md",
                expected: LinkClassification::Canonical,
                corrected: None,
            },
            Case {
                name: "root-level vault-root form",
                source: "docs/a.md",
                uri: "docs/b.md",
                expected: LinkClassification::LegacyRoot {
                    target: "docs/b.md".to_string(),
                },
                corrected: Some("./b.md"),
            },
            Case {
                name: "nested sibling",
                source: "docs/research/tooling/a.md",
                uri: "../a.md",
                expected: LinkClassification::Canonical,
                corrected: None,
            },
            Case {
                name: "deep dot dot",
                source: "docs/x/y/z/deep.md",
                uri: "../../../a.md",
                expected: LinkClassification::Canonical,
                corrected: None,
            },
            Case {
                name: "fragment stripped",
                source: "docs/research/tooling/a.md",
                uri: "./nested/b.md#section",
                expected: LinkClassification::Canonical,
                corrected: None,
            },
            Case {
                name: "fragment only",
                source: "docs/a.md",
                uri: "#section",
                expected: LinkClassification::NonVault,
                corrected: None,
            },
            Case {
                name: "legacy root with fragment",
                source: "docs/research/tooling/a.md",
                uri: "docs/a.md#top",
                expected: LinkClassification::LegacyRoot {
                    target: "docs/a.md".to_string(),
                },
                corrected: Some("../../a.md#top"),
            },
            Case {
                name: "legacy root from deep nesting",
                source: "docs/x/y/z/deep.md",
                uri: "docs/a.md",
                expected: LinkClassification::LegacyRoot {
                    target: "docs/a.md".to_string(),
                },
                corrected: Some("../../../a.md"),
            },
            Case {
                name: "legacy stem",
                source: "docs/research/tooling/a.md",
                uri: "deep.md",
                expected: LinkClassification::LegacyStem {
                    target: "docs/x/y/z/deep.md".to_string(),
                },
                corrected: Some("../../x/y/z/deep.md"),
            },
            Case {
                name: "ambiguous stem",
                source: "docs/research/tooling/a.md",
                uri: "note.md",
                expected: LinkClassification::Dead,
                corrected: None,
            },
            Case {
                name: "escape",
                source: "docs/a.md",
                uri: "../../escape.md",
                expected: LinkClassification::NonVault,
                corrected: None,
            },
            Case {
                name: "out-of-vault escape (normalises outside the content roots)",
                source: "docs/research/projects/a.md",
                uri: "../../../crates/x.md",
                expected: LinkClassification::NonVault,
                corrected: None,
            },
            Case {
                name: "outside the content roots",
                source: "docs/a.md",
                uri: "../note.md",
                expected: LinkClassification::NonVault,
                corrected: None,
            },
            Case {
                name: "non-markdown path",
                source: "docs/a.md",
                uri: "./notes.txt",
                expected: LinkClassification::NonVault,
                corrected: None,
            },
            Case {
                name: "scheme url",
                source: "docs/a.md",
                uri: "https://example.com/x.md",
                expected: LinkClassification::NonVault,
                corrected: None,
            },
            Case {
                name: "mailto",
                source: "docs/a.md",
                uri: "mailto:a@example.com",
                expected: LinkClassification::NonVault,
                corrected: None,
            },
            Case {
                name: "absolute path",
                source: "docs/a.md",
                uri: "/etc/passwd.md",
                expected: LinkClassification::NonVault,
                corrected: None,
            },
            Case {
                name: "dead",
                source: "docs/a.md",
                uri: "./missing.md",
                expected: LinkClassification::Dead,
                corrected: None,
            },
        ];
        for case in &cases {
            assert_eq!(
                classify_case(case.uri, case.source),
                case.expected,
                "classify {}",
                case.name
            );
            assert_eq!(
                corrected_case(case.uri, case.source),
                case.corrected.map(ToString::to_string),
                "corrected {}",
                case.name
            );
        }
    }

    #[test]
    fn custom_content_roots_gate_the_vault_link_rules() {
        let nodes = ["content/page.md"];
        let resolve = |_source: &str, candidate: &str| {
            nodes.contains(&candidate).then(|| candidate.to_string())
        };
        let resolve_stem = |_stem: &str| -> Option<String> { None };
        let custom = ContentRoots::new("content/", "issues");
        assert_eq!(
            classify_with_roots(
                "./page.md",
                "content/index.md",
                custom,
                resolve,
                resolve_stem
            ),
            LinkClassification::Canonical
        );
        assert_eq!(
            classify("./page.md", "content/index.md", resolve, resolve_stem),
            LinkClassification::NonVault
        );
    }
}
