// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Config wiki pages: the `nask://config/*`
//! page set is served through the one read dispatch, the generated
//! reference covers the whole registry, and the page registry is the
//! same table the dispatch and the listing share.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]

use std::fs;
use std::path::PathBuf;

use nask_core::config;
use nask_core::guide;
use nask_core::resources::{self, ResourceCaching};
use nask_core::vault::Vault;

fn temp_vault(name: &str) -> PathBuf {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-config-res-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "TEST").unwrap();
    dir
}

#[test]
fn reference_page_covers_every_registry_key() {
    let page = config::reference_page();
    for entry in config::REGISTRY {
        assert!(
            page.contains(entry.key),
            "reference page omits registry key {}",
            entry.key
        );
    }
    // The page carries the set-ability vocabulary so readers can decode
    // each row.
    assert!(page.contains("set-list"), "{page}");
    assert!(page.contains("read-only"), "{page}");
}

#[test]
fn reference_page_lists_the_retired_archive_keys_after_the_archive_table() {
    let page = config::reference_page();
    let archive = page.split_once("## archive\n").map_or_else(
        || panic!("the reference page carries the archive domain"),
        |(_, rest)| rest,
    );
    let section = archive.split("\n## ").next().unwrap_or(archive);
    let table_row = section
        .find("| `archive.segment.max_bytes`")
        .unwrap_or_else(|| panic!("the archive table renders its last live row"));
    let retired_heading = section
        .find("Retired keys")
        .unwrap_or_else(|| panic!("the archive section names its retired keys"));
    assert!(
        retired_heading > table_row,
        "the retired-key list follows the archive table"
    );
    let retired_list = &section[retired_heading..];
    for retired in nask_core::archive::RETIRED_ARCHIVE_KEYS {
        let key = format!("archive.{}", retired.key);
        assert!(
            retired_list.contains(&format!("`{key}`")),
            "the archived reference lists the retired key {key}: {retired_list}"
        );
        assert!(
            !config::REGISTRY.iter().any(|entry| entry.key == key),
            "{key} is retired and must not become a registry row"
        );
    }
    assert!(
        retired_list.contains("is retired"),
        "the retired-key entry carries its route text: {retired_list}"
    );
    assert!(
        retired_list.contains("archive.segment.max_bytes"),
        "the route text names the replacement bound: {retired_list}"
    );
    assert!(
        retired_list.contains("nask vault doctor fix --only archive"),
        "the route text names the sanctioned repair: {retired_list}"
    );
}

#[test]
fn every_config_page_is_served_static_and_nonempty() {
    let root = temp_vault("pages");
    let vault = Vault::discover(&root).unwrap();
    let uris: Vec<&str> = guide::config_pages().map(|page| page.uri).collect();
    assert_eq!(uris.len(), 10, "9 authored pages + 1 runtime-rendered");
    for uri in uris {
        let (body, caching) = resources::read_resource_uri(&vault, uri)
            .unwrap_or_else(|error| panic!("{uri} must be served: {error}"));
        assert!(!body.trim().is_empty(), "{uri} serves an empty body");
        assert!(
            body.starts_with("# "),
            "{uri} must start with a markdown H1: {}",
            &body[..body.len().min(80)]
        );
        assert_eq!(
            caching,
            ResourceCaching::Static,
            "{uri} is a static reference (identical for every vault)"
        );
    }
}

#[test]
fn unknown_uri_message_names_the_config_family() {
    let root = temp_vault("unknown");
    let vault = Vault::discover(&root).unwrap();
    let error = resources::read_resource_uri(&vault, "nask://config/nope").unwrap_err();
    let rendered = error.to_string();
    assert!(rendered.contains("nask://config/reference"), "{rendered}");
}

#[test]
fn reference_page_env_footer_renders_the_env_shadow_set() {
    let page = config::reference_page();
    let footer = page.rsplit("\n\n").next().unwrap_or(&page);
    let expected = format!(
        "Env shadows (`{}`)\nwin over the file; `nask config where` lists the ones in effect.",
        config::ENV_SHADOWS.join("` / `")
    );
    assert_eq!(
        footer.trim(),
        expected,
        "the footer is rendered from config::ENV_SHADOWS"
    );
}
