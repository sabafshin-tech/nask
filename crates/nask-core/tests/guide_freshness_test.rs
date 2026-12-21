// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Guide-output freshness gates: every checked-in generated file is
//! regenerated in memory from its source and byte-compared, and every
//! runtime-rendered page pins both of its forms — the checked-in wiki
//! mirror equals the mirror render and the served bytes equal the
//! registry-link form of that render.
//!
//! The wiki tree is the single authored source; `cargo xtask guides` is
//! its only writer. This test is the CI half of the freshness gate; the
//! generator's `--check` mode is the manual/pre-commit half, and both
//! walk the same registry table ([`nask_core::guide::PAGES`]).
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;
use std::path::PathBuf;

use nask_core::guide::{self, PageSource, RuntimeBytes, SeeAlsoEntry};
use nask_core::resources;
use nask_core::vault::Vault;

/// The repository root (`crates/nask-core` → `../..`).
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

/// The byte offset of the first difference between two strings.
fn first_difference(rendered: &str, on_disk: &str) -> usize {
    rendered
        .bytes()
        .zip(on_disk.bytes())
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| rendered.len().min(on_disk.len()))
}

/// Freshness: regenerate every output in memory and byte-compare it with
/// the checked-in file. A hand edit to either generated side fails here,
/// naming the file and the regeneration command.
#[test]
fn every_checked_in_output_is_current() {
    let root = repo_root();
    let wiki_root = root.join("wiki");
    let core_root = root.join("crates").join("nask-core");
    for page in guide::PAGES {
        match &page.source {
            PageSource::Authored { resource_path, .. } => {
                let source = fs::read_to_string(wiki_root.join(page.wiki_path))
                    .unwrap_or_else(|error| panic!("wiki/{}: {error}", page.wiki_path));
                let rendered = guide::render_resource_page(page.wiki_path, &source)
                    .expect("the wiki source renders");
                let on_disk = fs::read_to_string(core_root.join(resource_path))
                    .unwrap_or_else(|error| panic!("{resource_path}: {error}"));
                assert!(
                    rendered == on_disk,
                    "{resource_path} is stale (first difference at byte {}) — \
                     run `cargo xtask guides` to regenerate it from wiki/{}",
                    first_difference(&rendered, &on_disk),
                    page.wiki_path
                );
            }
            PageSource::Runtime { bytes } => {
                let rendered = bytes.render();
                let mirror = fs::read_to_string(wiki_root.join(page.wiki_path))
                    .unwrap_or_else(|error| panic!("wiki/{}: {error}", page.wiki_path));
                assert!(
                    rendered == mirror,
                    "wiki/{} is stale (first difference at byte {}) — \
                     run `cargo xtask guides` to regenerate the mirror",
                    page.wiki_path,
                    first_difference(&rendered, &mirror)
                );
            }
        }
    }
}

/// Two-form freshness through the serving path: for every runtime page
/// the checked-in wiki mirror equals the mirror render, and the served
/// bytes equal the registry-link form of that render.
#[test]
fn runtime_pages_pin_mirror_and_served_forms() {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-guide-fresh-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let vault = Vault::init(&dir, "TEST").expect("vault init");
    let root = repo_root();
    let mut runtime_pages = 0;
    for page in guide::PAGES {
        if let PageSource::Runtime { bytes } = &page.source {
            runtime_pages += 1;
            let rendered = bytes.render();
            let mirror = fs::read_to_string(root.join("wiki").join(page.wiki_path))
                .unwrap_or_else(|error| panic!("wiki/{}: {error}", page.wiki_path));
            assert!(
                rendered == mirror,
                "wiki/{} is stale (first difference at byte {}) — \
                 run `cargo xtask guides` to regenerate the mirror",
                page.wiki_path,
                first_difference(&rendered, &mirror)
            );
            let expected_served = guide::render_resource_page(page.wiki_path, &rendered)
                .unwrap_or_else(|error| panic!("{}: {error}", page.uri));
            let (served, _) = resources::read_resource_uri(&vault, page.uri)
                .unwrap_or_else(|error| panic!("{} must be served: {error}", page.uri));
            assert!(
                served == expected_served,
                "{} served bytes differ from the resource form of its wiki mirror \
                 (first difference at byte {}) — run `cargo xtask guides` and keep the \
                 serving path on the registry-link transform",
                page.uri,
                first_difference(&served, &expected_served)
            );
            for target in guide::link_targets(&served) {
                assert!(
                    !target.starts_with("./") && !target.starts_with("../"),
                    "{} served bytes carry a relative page link {target:?}",
                    page.uri
                );
            }
        }
    }
    assert!(
        runtime_pages >= 1,
        "the registry must keep at least one runtime-rendered page"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The hybrid class composes an authored half with a generated
/// catalogue — the shape of a runtime page that renders a catalogue —
/// and both classes append the bound See-also tail in the mirror form.
/// The authored prose, one blank line, then the catalogue (its leading
/// blank lines trimmed), then `## See also` with relative Markdown links.
#[test]
fn the_hybrid_class_composes_authored_prose_with_a_catalogue() {
    fn catalogue() -> String {
        "\n\n## Catalogue\n\n| Key | Meaning |\n| --- | --- |\n".to_string()
    }
    const SEE_ALSO: &[SeeAlsoEntry] = &[
        SeeAlsoEntry {
            label: "Target",
            target: "./target.md",
            description: "a target page.",
        },
        SeeAlsoEntry {
            label: "Other",
            target: "../other.md",
            description: "another page.",
        },
    ];
    let hybrid = RuntimeBytes::Hybrid {
        authored: "# Title\n\nProse.\n",
        catalogue,
        see_also: SEE_ALSO,
    };
    assert_eq!(
        hybrid.render(),
        "# Title\n\nProse.\n\n## Catalogue\n\n| Key | Meaning |\n| --- | --- |\n\n\
         ## See also\n\n- [Target](./target.md) — a target page.\n\
         - [Other](../other.md) — another page.\n"
    );
    let generated = RuntimeBytes::Generated {
        render: catalogue,
        see_also: SEE_ALSO,
    };
    assert_eq!(
        generated.render(),
        "\n\n## Catalogue\n\n| Key | Meaning |\n| --- | --- |\n\n\
         ## See also\n\n- [Target](./target.md) — a target page.\n\
         - [Other](../other.md) — another page.\n"
    );
}
