// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Every bundled template's `## Related` scaffold must teach a destination
//! that resolves for its type.
//!
//! `doc create` places a doc by type: `adr` under `docs/adr/`,
//! `research-note` under `docs/research/<category>/`, every other
//! template-shaped type under its built-in family directory
//! (`knowledge/`, `engineering/`, `research/`, `planning/`), and a type
//! with no built-in placement (the register types, and `raw`) at the docs
//! root. A declared `doc_types.<name>.dir` overrides the built-in family
//! for that type. A scaffold under `resources/templates/docs/**` that
//! points anywhere else teaches a link the user cannot resolve once the
//! placeholder is substituted, and nothing else catches it: the placeholder
//! prose sits inside an HTML comment, `nask lint` walks `docs/` and
//! `issues/` (never `resources/`), and the rumdl hook excludes `resources/`.
//!
//! The guard derives each type's created directory from the create path
//! itself (a scratch-vault `doc create`) rather than restating the
//! placement rule, so a placement change re-points the expectation instead
//! of silently diverging from it.
//!
//! The destination's final segment names its target type
//! (`<research-note-slug>.md` → `research-note`, an optional `related-`
//! prefix is dropped). When that name is a bundled type, the scaffold must
//! resolve into that type's created directory. A placeholder naming no
//! bundled type is asserted weakly — its directory must be a directory some
//! bundled type is created in. A destination carrying no `-slug>`
//! placeholder (a literal path such as the session-note's journal
//! convention) is not asserted.

#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use nask_core::doc;
use nask_core::vault::Vault;

/// The bundled doc templates' directory, from the crate manifest.
fn templates_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/templates/docs")
}

/// Every bundled template file, sorted: `(type name, path)`. A template's
/// file stem is the doc type it is registered for.
fn bundled_templates() -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("template dir readable") {
            let path = entry.expect("template entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                out.push(path);
            }
        }
    }

    let mut files = Vec::new();
    walk(&templates_dir(), &mut files);
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .expect("template file stem")
                .to_string();
            (name, path)
        })
        .collect()
}

/// The `## Related` scaffold destinations of one template, in source order.
fn related_destinations(text: &str) -> Vec<String> {
    let mut destinations = Vec::new();
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("- Related docs: [") else {
            continue;
        };
        let Some((_, rest)) = rest.split_once("](") else {
            continue;
        };
        if let Some((destination, _)) = rest.split_once(')') {
            destinations.push(destination.to_string());
        }
    }
    destinations
}

/// Each bundled type's created directory, as vault-relative segments,
/// derived from the real create path in a scratch vault.
fn created_dirs() -> BTreeMap<String, Vec<String>> {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-scaffold-path-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch vault dir");
    let vault = Vault::init(&dir, "NASK").expect("scratch vault init");

    let mut dirs = BTreeMap::new();
    for (name, _) in bundled_templates() {
        let created = doc::create_doc(&vault, &name, &name, None)
            .unwrap_or_else(|error| panic!("doc create --type {name} failed: {error}"));
        let relative = created
            .path
            .strip_prefix(&vault.root)
            .expect("created path under the vault root");
        let parent = relative.parent().expect("created path has a parent");
        let segments = parent
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect();
        dirs.insert(name, segments);
    }

    fs::remove_dir_all(&dir).ok();
    dirs
}

/// Resolve a scaffold destination's directory against the source type's
/// created directory.
fn resolve(source: &[String], destination: &str) -> Vec<String> {
    let mut resolved = source.to_vec();
    let directory = destination.rsplit_once('/').map_or(".", |(dir, _)| dir);
    for segment in directory.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                resolved.pop();
            }
            other => resolved.push(other.to_string()),
        }
    }
    resolved
}

/// The bundled type a destination's final segment names, when it names one.
fn target_type(destination: &str, types: &BTreeSet<String>) -> Option<String> {
    let last = destination.rsplit('/').next()?;
    let inner = last.strip_prefix('<')?.strip_suffix("-slug>.md")?;
    let name = inner.strip_prefix("related-").unwrap_or(inner);
    types.contains(name).then(|| name.to_string())
}

/// Compare a resolved destination against the expected created directory: a
/// `<...>` placeholder segment in the destination matches any one segment.
fn segments_match(resolved: &[String], expected: &[String]) -> bool {
    resolved.len() == expected.len()
        && resolved
            .iter()
            .zip(expected)
            .all(|(actual, wanted)| actual.starts_with('<') || actual == wanted)
}

fn render(segments: &[String]) -> String {
    if segments.is_empty() {
        "(vault root)".to_string()
    } else {
        segments.join("/")
    }
}

#[test]
fn every_related_scaffold_resolves_for_its_type() {
    let templates = bundled_templates();
    let dirs = created_dirs();
    let types: BTreeSet<String> = templates.iter().map(|(name, _)| name.clone()).collect();

    let mut failures = Vec::new();
    let mut checked = 0;
    for (source_type, path) in &templates {
        let text = fs::read_to_string(path).expect("template readable");
        let source_dir = dirs.get(source_type).expect("source created dir");
        for destination in related_destinations(&text) {
            let resolved = resolve(source_dir, &destination);
            match target_type(&destination, &types) {
                Some(target) => {
                    checked += 1;
                    let expected = dirs.get(&target).expect("target created dir");
                    if !segments_match(&resolved, expected) {
                        failures.push(format!(
                            "{source_type}: {destination} resolves to {} from {}, \
                             but {target} is created in {}",
                            render(&resolved),
                            render(source_dir),
                            render(expected)
                        ));
                    }
                }
                None if destination.contains("-slug>") => {
                    checked += 1;
                    if !dirs.values().any(|dir| dir == &resolved) {
                        failures.push(format!(
                            "{source_type}: {destination} resolves to {} from {}, \
                             which is not a directory any bundled type is created in",
                            render(&resolved),
                            render(source_dir)
                        ));
                    }
                }
                None => {}
            }
        }
    }

    assert!(
        checked > 0,
        "no scaffold destination was checked — the extraction or the template tree broke"
    );
    assert!(
        failures.is_empty(),
        "template scaffolds teaching an unresolvable path:\n{}",
        failures.join("\n")
    );
}
