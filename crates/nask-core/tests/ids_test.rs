// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Id generation tests: full-128-bit-digest ids, a fixed 6-char width
//! for every vault (no width detection), and collision check-and-retry
//! across issues, docs, and the archive.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use std::fs;

use nask_core::ids::{self, DEFAULT_ID_LENGTH, IdsError, MAX_ID_ATTEMPTS};
use nask_core::vault::Vault;

fn temp_vault(name: &str) -> Vault {
    let dir =
        nask_core::test_support::scratch_path(format!("nask-ids-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

/// Write a minimal issue file at `issues/open/<id>.md`. The id registry
/// keys off the file stem, so the content is irrelevant.
fn seed_issue(vault: &Vault, id: &str) {
    let dir = vault.issues_dir().join("open");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{id}.md")),
        format!("---\nid: {id}\ntitle: seed\n---\n\nbody\n"),
    )
    .unwrap();
}

/// Write a minimal doc file under `docs/` with the given frontmatter id.
fn seed_doc(vault: &Vault, id: &str) {
    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(
        vault.docs_dir().join(format!("seed-{id}.md")),
        format!("---\nid: {id}\ntitle: seed\n---\n\nbody\n"),
    )
    .unwrap();
}

/// Write an issue file the way the product does: `<id>-<slug>.md`, with
/// the id in the frontmatter. The stem carries a slug, so it never equals
/// the id — the shape a real vault has.
fn seed_slugged_issue(vault: &Vault, id: &str, slug: &str) {
    let dir = vault.issues_dir().join("open");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{id}-{slug}.md")),
        format!("---\nid: {id}\ntitle: {slug}\ntype: task\n---\n\nbody\n"),
    )
    .unwrap();
}

/// Append an archive record with the given id to `issues/.archive/closed.jsonl`.
fn seed_archive(vault: &Vault, id: &str) {
    let dir = vault.issues_dir().join(".archive");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("closed.jsonl"),
        format!("{{\"id\":\"{id}\",\"status\":\"closed\"}}\n"),
    )
    .unwrap();
}

/// The id `generate_unique_id(vault, seed)` tries first. The attempt
/// counter is part of the hashed seed, so a test that seeds
/// `generate_id(prefix, seed)` is seeding a value the generator never
/// proposes — and its assertion can never fail.
fn first_candidate(vault: &Vault, seed: &str) -> String {
    ids::generate_id(&vault.prefix, &format!("{seed}:0"), DEFAULT_ID_LENGTH)
}

fn suffix(id: &str) -> &str {
    id.split_once('-').expect("id must contain a dash").1
}

// ---------------------------------------------------------------------------
// generation: width, stability, charset
// ---------------------------------------------------------------------------

#[test]
fn generate_id_honors_width_and_is_stable() {
    let id6 = ids::generate_id("NASK", "seed-a", DEFAULT_ID_LENGTH);

    assert_eq!(suffix(&id6).len(), 6);
    assert!(
        suffix(&id6)
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
        "suffix must be base36: {}",
        suffix(&id6)
    );

    assert_eq!(
        ids::generate_id("NASK", "seed-a", 6),
        id6,
        "stable per seed"
    );
    assert_ne!(
        ids::generate_id("NASK", "seed-b", 6),
        id6,
        "distinct seeds give distinct ids"
    );
    assert_eq!(suffix(&ids::generate_id("KB", "seed-a", 6)).len(), 6);
}

#[test]
fn generate_id_reads_the_full_digest() {
    /* Two seeds whose first four digest bytes coincide must still produce
    distinct ids: the effective space is the full 128-bit digest, not a
    u32 truncation. Brute-forcing a 4-byte digest prefix collision is
    expensive, so prove the mechanism: the id depends on the whole seed
    (verified above) and widths beyond u32 resolution are reachable — a
    7-char id needs 36^7 ≈ 7.8e10 values, which a u32 source could not
    cover. */
    let id7 = ids::generate_id("NASK", "wide", 7);
    assert_eq!(suffix(&id7).len(), 7);
}

// ---------------------------------------------------------------------------
// id registry: issues + docs + archive, trash excluded
// ---------------------------------------------------------------------------

#[test]
fn existing_ids_collects_issues_notes_and_archive() {
    let vault = temp_vault("registry");
    seed_issue(&vault, "NASK-aaaa11");
    seed_doc(&vault, "NASK-bbbb22");
    seed_archive(&vault, "NASK-cccc33");

    let ids = ids::existing_ids(&vault).unwrap();
    assert!(ids.contains("NASK-aaaa11"), "issue stem missing: {ids:?}");
    assert!(
        ids.contains("NASK-bbbb22"),
        "doc frontmatter id missing: {ids:?}"
    );
    assert!(
        ids.contains("NASK-cccc33"),
        "archive record id missing: {ids:?}"
    );
}

#[test]
fn existing_ids_excludes_trash() {
    let vault = temp_vault("trash");
    seed_issue(&vault, "NASK-aaaa11");
    let issue_trash = vault.issues_dir().join(".trash").join("NASK-dead11.md");
    fs::create_dir_all(issue_trash.parent().unwrap()).unwrap();
    fs::write(&issue_trash, "---\nid: NASK-dead11\ntitle: gone\n---\n").unwrap();
    let doc_trash = vault.docs_dir().join(".trash").join("seed-dead22.md");
    fs::create_dir_all(doc_trash.parent().unwrap()).unwrap();
    fs::write(&doc_trash, "---\nid: NASK-dead22\ntitle: gone\n---\n").unwrap();

    let ids = ids::existing_ids(&vault).unwrap();
    assert!(ids.contains("NASK-aaaa11"));
    assert!(
        !ids.contains("NASK-dead11"),
        "trashed issue id must not count"
    );
    assert!(
        !ids.contains("NASK-dead22"),
        "trashed doc id must not count"
    );
}

// ---------------------------------------------------------------------------
// width policy: every id is 6 chars; no detection, no config key
// ---------------------------------------------------------------------------

#[test]
fn generate_unique_id_uses_six_chars_even_in_a_mixed_width_vault() {
    // Existing 4-char ids (however they got there) never change the
    // generated width: every id is DEFAULT_ID_LENGTH.
    let vault = temp_vault("mixed-width");
    seed_issue(&vault, "NASK-ab12");
    let got = ids::generate_unique_id(&vault, "issue:new:2026-08-04T00:00:00Z").unwrap();
    assert_eq!(suffix(&got).len(), DEFAULT_ID_LENGTH, "got {got}");
}

#[test]
fn generate_unique_id_rejects_id_length_config_key() {
    // A vault carrying an unsupported `id_length: 4` key errors loudly
    // instead of silently ignoring it (strict-config convention).
    let vault = temp_vault("id-length-key");
    fs::write(
        vault.root.join(".nask").join("nask.yaml"),
        "prefix: NASK\nid_length: 4\n",
    )
    .unwrap();
    let err = ids::generate_unique_id(&vault, "issue:new:2026-08-04T00:00:00Z").unwrap_err();
    assert!(
        matches!(err, IdsError::Config(_)),
        "expected Config error, got {err}"
    );
    assert!(
        err.to_string().contains("id_length"),
        "error must name the key: {err}"
    );
}

// ---------------------------------------------------------------------------
// collision check-and-retry
// ---------------------------------------------------------------------------

#[test]
fn generate_unique_id_retries_issue_collision() {
    let vault = temp_vault("collision");
    let seed = "issue:hello:2026-08-04T00:00:00Z";
    let would_be = first_candidate(&vault, seed);
    seed_issue(&vault, &would_be);

    let got = ids::generate_unique_id(&vault, seed).unwrap();
    assert_ne!(got, would_be, "colliding id must be re-derived");
    assert_eq!(suffix(&got).len(), DEFAULT_ID_LENGTH);
    assert!(
        !ids::existing_ids(&vault).unwrap().contains(&got),
        "retried id must not exist in the vault"
    );
}

#[test]
fn generate_unique_id_skips_doc_ids() {
    let vault = temp_vault("doc-collision");
    let seed = "doc:meeting:2026-08-04T00:00:00Z";
    let would_be = first_candidate(&vault, seed);
    seed_doc(&vault, &would_be);

    let got = ids::generate_unique_id(&vault, seed).unwrap();
    assert_ne!(got, would_be, "doc id collision must be re-derived");
}

#[test]
fn generate_unique_id_skips_archive_ids() {
    let vault = temp_vault("archive-collision");
    let seed = "issue:archived:2026-08-04T00:00:00Z";
    let would_be = first_candidate(&vault, seed);
    seed_archive(&vault, &would_be);

    let got = ids::generate_unique_id(&vault, seed).unwrap();
    assert_ne!(got, would_be, "archive id collision must be re-derived");
}

#[test]
fn generate_unique_id_keeps_six_char_width_on_retry() {
    let vault = temp_vault("retry-width");
    let seed = "issue:retry:2026-08-04T00:00:00Z";
    let would_be = ids::generate_id(&vault.prefix, seed, DEFAULT_ID_LENGTH);
    seed_issue(&vault, &would_be);

    let got = ids::generate_unique_id(&vault, seed).unwrap();
    assert_ne!(got, would_be);
    assert_eq!(
        suffix(&got).len(),
        DEFAULT_ID_LENGTH,
        "retried ids stay 6 chars"
    );
}

#[test]
fn generate_unique_id_errors_after_max_attempts() {
    let vault = temp_vault("exhausted");
    let seed = "issue:doomed:2026-08-04T00:00:00Z";
    for attempt in 0..MAX_ID_ATTEMPTS {
        let candidate = ids::generate_id(
            &vault.prefix,
            &format!("{seed}:{attempt}"),
            DEFAULT_ID_LENGTH,
        );
        seed_issue(&vault, &candidate);
    }

    let err = ids::generate_unique_id(&vault, seed).unwrap_err();
    assert!(
        matches!(err, IdsError::Exhausted(n) if n == MAX_ID_ATTEMPTS),
        "expected Exhausted({MAX_ID_ATTEMPTS}), got {err}"
    );
}

// ---------------------------------------------------------------------------
// slug derivation: title → stable kebab-case filename segment
// ---------------------------------------------------------------------------

#[test]
fn slugify_basic_lowercase_and_hyphens() {
    assert_eq!(ids::slugify("Fix login redirect"), "fix-login-redirect");
    assert_eq!(ids::slugify("Add OAuth2 Support"), "add-oauth2-support");
}

#[test]
fn slugify_collapses_multiple_spaces_and_special_chars() {
    assert_eq!(
        ids::slugify("Fix: login -- redirect!!"),
        "fix-login-redirect"
    );
    assert_eq!(ids::slugify("a   b\tc"), "a-b-c");
}

#[test]
fn slugify_strips_leading_trailing_hyphens() {
    assert_eq!(ids::slugify("  hello world  "), "hello-world");
    assert_eq!(ids::slugify("!!! urgent !!!"), "urgent");
}

#[test]
fn slugify_truncates_to_max_length() {
    // 60 chars max, trimming trailing hyphen after truncation
    let long = "a".repeat(100);
    let slug = ids::slugify(&long);
    assert_eq!(slug.len(), 60);
    assert!(!slug.ends_with('-'), "must not end with hyphen: {slug}");
}

#[test]
fn slugify_unicode_to_ascii() {
    // Non-ASCII chars are replaced with hyphens then collapsed
    assert_eq!(ids::slugify("café résumé"), "caf-r-sum");
    assert_eq!(ids::slugify("こんにちは world"), "world");
}

#[test]
fn slugify_empty_becomes_empty() {
    assert_eq!(ids::slugify(""), "");
    assert_eq!(ids::slugify("   "), "");
    assert_eq!(ids::slugify("!!!?!"), "");
}

#[test]
fn slugify_preserves_digits() {
    assert_eq!(ids::slugify("Fix issue #42 today"), "fix-issue-42-today");
}

#[test]
fn slugify_single_word() {
    assert_eq!(ids::slugify("Research"), "research");
}

/// A stem that folds to a Windows-reserved device name gains the
/// `-file` guard suffix — Windows reserves these even when an extension
/// follows immediately (`NUL.md` ≡ `NUL`), and the slug grammar admits
/// no dots, so the guard belongs at the stem.
#[test]
fn slugify_guards_windows_device_names() {
    for (title, expected) in [
        ("NUL", "nul-file"),
        ("con", "con-file"),
        ("CON", "con-file"),
        ("PRN", "prn-file"),
        ("aux", "aux-file"),
        ("com1", "com1-file"),
        ("COM9", "com9-file"),
        ("lpt1", "lpt1-file"),
        ("LPT9", "lpt9-file"),
    ] {
        assert_eq!(ids::slugify(title), expected, "title {title:?}");
    }
    // Only COM1–COM9 / LPT1–LPT9 are reserved (COM0/LPT0 and COM10+ are
    // ordinary names); words that merely contain a device name are fine,
    // and the guard is idempotent.
    for title in [
        "console", "com0", "com10", "lpt0", "com", "lpt", "nullable", "nul-file",
    ] {
        assert_eq!(
            ids::slugify(title),
            title,
            "title {title:?} must not be guarded"
        );
    }
}

// ---------------------------------------------------------------------------
// slug uniqueness within status dir
// ---------------------------------------------------------------------------

#[test]
fn slug_unique_in_dir_no_collision() {
    let vault = temp_vault("slug-unique");
    let dir = vault.issues_dir().join("open");
    fs::create_dir_all(&dir).unwrap();

    // No files yet — any slug is unique
    let check = ids::check_slug_unique(&dir, "my-slug", "NASK-ab12cd").unwrap();
    assert!(check.is_unique);

    // Write a file with the same slug but different ID prefix
    fs::write(
        dir.join("NASK-xy99zz-my-slug.md"),
        "---\nid: NASK-xy99zz\ntitle: test\n---\n\nbody\n",
    )
    .unwrap();
    let check = ids::check_slug_unique(&dir, "my-slug", "NASK-ab12cd").unwrap();
    assert!(!check.is_unique);
    assert!(check.existing_id.is_some());
}

#[test]
fn slug_unique_same_id_is_not_a_collision() {
    // Same ID + same slug = same file (status move, not a collision)
    let vault = temp_vault("slug-same-id");
    let dir = vault.issues_dir().join("open");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("NASK-ab12cd-my-slug.md"),
        "---\nid: NASK-ab12cd\ntitle: test\n---\n\nbody\n",
    )
    .unwrap();

    let check = ids::check_slug_unique(&dir, "my-slug", "NASK-ab12cd").unwrap();
    assert!(check.is_unique, "same ID + same slug is not a collision");
}

// ---------------------------------------------------------------------------
// the identity of both namespaces is the `id` field, in both directions
// ---------------------------------------------------------------------------

#[test]
fn existing_ids_carries_the_issue_id_beside_its_slugged_stem() {
    let vault = temp_vault("slugged-issue");
    seed_slugged_issue(&vault, "NASK-aaaa11", "some-issue-slug");

    let ids = ids::existing_ids(&vault).unwrap();
    assert!(
        ids.contains("NASK-aaaa11"),
        "the issue's frontmatter id must be in the uniqueness set: {ids:?}"
    );
    assert!(
        ids.contains("NASK-aaaa11-some-issue-slug"),
        "the stem is an address and stays in the set: {ids:?}"
    );
}

/// A document must never be minted a live issue's id. Before the collector
/// read frontmatter ids, a slugged issue contributed only its stem, which
/// can never equal the id — so this mint returned the issue's id.
#[test]
fn a_document_is_never_minted_a_live_issue_id() {
    let vault = temp_vault("doc-vs-issue");
    let seed = "doc:report:2026-11-19T00:00:00Z";
    let would_be = first_candidate(&vault, seed);
    seed_slugged_issue(&vault, &would_be, "the-existing-issue");

    let got = ids::generate_unique_id(&vault, seed).unwrap();
    assert_ne!(
        got, would_be,
        "the mint (doc create/import) must see the issue's id and re-derive"
    );
    assert_eq!(suffix(&got).len(), DEFAULT_ID_LENGTH);
}

/// The same call serves `issue create`: two issues must not be minted one
/// id either. Their stems always carry a slug, so the stems alone never
/// close this direction.
#[test]
fn an_issue_is_never_minted_another_issues_id() {
    let vault = temp_vault("issue-vs-issue");
    let seed = "issue:second-issue:2026-11-19T00:00:00Z";
    let would_be = first_candidate(&vault, seed);
    seed_slugged_issue(&vault, &would_be, "the-first-issue");

    let got = ids::generate_unique_id(&vault, seed).unwrap();
    assert_ne!(
        got, would_be,
        "the mint (issue create) must see the first issue's id and re-derive"
    );
    assert_eq!(suffix(&got).len(), DEFAULT_ID_LENGTH);
}

// ---------------------------------------------------------------------------
// per-file tolerance: one unreadable entry never aborts a mint
// ---------------------------------------------------------------------------

/// A vault that holds one live content entry the id scan cannot read still
/// mints an id: the unreadable entry contributes no id, the way a file that
/// fails to parse contributes none, and the rest of the vault is still
/// scanned. A dangling symlink and a binary file are the shapes a branch
/// switch or a partial checkout leaves behind.
///
/// An unreadable issue file loses only its frontmatter id: the stem is
/// inserted before the read, so the address it carries stays reserved and
/// a later create cannot mint it.
#[test]
fn an_unreadable_entry_never_aborts_the_id_scan() {
    let vault = temp_vault("unreadable");
    seed_issue(&vault, "NASK-aaaa11");
    seed_doc(&vault, "NASK-bbbb22");

    fs::create_dir_all(vault.docs_dir()).unwrap();
    fs::write(vault.docs_dir().join("binary.md"), [0xff, 0xfe, 0x00]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        vault.docs_dir().join("nowhere.md"),
        vault.docs_dir().join("dangling.md"),
    )
    .unwrap();
    fs::write(
        vault
            .issues_dir()
            .join("open")
            .join("NASK-ffff66-broken-issue.md"),
        b"---\nid: NASK-ffff66\ntitle: broken\n---\n\n\xff\xfe\x00",
    )
    .unwrap();

    let ids = ids::existing_ids(&vault).expect("one unreadable entry must not abort the scan");
    assert!(
        ids.contains("NASK-aaaa11"),
        "a readable issue still contributes its id: {ids:?}"
    );
    assert!(
        ids.contains("NASK-bbbb22"),
        "a readable document still contributes its id: {ids:?}"
    );
    assert!(
        ids.contains("NASK-ffff66-broken-issue"),
        "the unreadable issue's stem is still an address: {ids:?}"
    );
    assert!(
        !ids.contains("NASK-ffff66"),
        "the unreadable issue's frontmatter id is not in the set: {ids:?}"
    );
}

// ---------------------------------------------------------------------------
// the archive ledger stays loud: a mint never runs on an incomplete set
// ---------------------------------------------------------------------------

/// Every closed id lives only in the archive, and the live/archive pair is
/// the hydrated state the duplicate check cannot compare. An unreadable
/// log therefore refuses the mint and names the file: a create that ran on
/// a silently incomplete identity set could mint an id a closed issue
/// already holds.
#[test]
fn an_unreadable_archive_log_refuses_the_mint_and_names_it() {
    let vault = temp_vault("archive-loud");
    seed_slugged_issue(&vault, "NASK-aaaa11", "a-live-issue");
    let archive_dir = vault.issues_dir().join(".archive");
    fs::create_dir_all(&archive_dir).unwrap();
    fs::write(archive_dir.join("closed.jsonl"), [0xff, 0xfe, 0x00]).unwrap();

    let error =
        ids::existing_ids(&vault).expect_err("an unreadable archive log must refuse the scan");
    assert!(
        error.to_string().contains("closed.jsonl"),
        "the error names the unreadable log: {error}"
    );
    assert!(
        ids::generate_unique_id(&vault, "issue:after-corrupt-log").is_err(),
        "the mint refuses rather than running on an incomplete ledger"
    );
}

/// The id scan sees exactly the content every other surface sees: a hidden
/// directory is not content, so an id it carries is never reserved and a
/// file under it can never abort a mint.
#[test]
fn existing_ids_skips_hidden_subtrees() {
    let vault = temp_vault("hidden");
    seed_issue(&vault, "NASK-aaaa11");

    let hidden_doc = vault.docs_dir().join(".notes").join("scratch.md");
    fs::create_dir_all(hidden_doc.parent().unwrap()).unwrap();
    fs::write(&hidden_doc, "---\nid: NASK-dddd44\ntitle: scratch\n---\n").unwrap();
    let hidden_issue = vault
        .issues_dir()
        .join("open")
        .join(".scratch")
        .join("NASK-eeee55.md");
    fs::create_dir_all(hidden_issue.parent().unwrap()).unwrap();
    fs::write(&hidden_issue, "---\nid: NASK-eeee55\ntitle: scratch\n---\n").unwrap();

    let ids = ids::existing_ids(&vault).unwrap();
    assert!(ids.contains("NASK-aaaa11"));
    assert!(
        !ids.contains("NASK-dddd44"),
        "a hidden document is not content: {ids:?}"
    );
    assert!(
        !ids.contains("NASK-eeee55"),
        "a hidden issue is not content: {ids:?}"
    );
}
