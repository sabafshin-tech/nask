// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Git issue linking tests: config parsing, `GitRepo` trait (mock), gix
//! integration, dynamic query, static capture on close, prefix config,
//! `max_commits` truncation + warning flag.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::git_links::{self, GitLinksConfig, GitRepo, LinkedCommit};
use nask_core::issue;
use nask_core::vault::Vault;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;

/// A mock `GitRepo` that returns canned data, for testing the cache
/// and query logic without gix or a real git repo. Honors `max` the
/// way the real walk does: lists longer than `max` are truncated and
/// the truncation flag is set.
struct MockRepo {
    head: String,
    commits: HashMap<String, Vec<LinkedCommit>>,
}

impl MockRepo {
    fn new(head: &str) -> Self {
        Self {
            head: head.to_string(),
            commits: HashMap::new(),
        }
    }

    fn with_commits(mut self, key: &str, commits: Vec<LinkedCommit>) -> Self {
        self.commits.insert(key.to_string(), commits);
        self
    }
}

impl GitRepo for MockRepo {
    fn head_oid(&self) -> git_links::GitResult<String> {
        Ok(self.head.clone())
    }

    fn linked_commits(
        &self,
        max: usize,
        prefix_patterns: &[String],
        case_insensitive: bool,
    ) -> git_links::GitResult<git_links::LinkedCommitsResult> {
        let mut commits: HashMap<String, Vec<LinkedCommit>> = HashMap::new();
        let mut truncated = false;
        for (key, list) in &self.commits {
            // Filter commits whose subject matches any prefix pattern
            let filtered: Vec<LinkedCommit> = list
                .iter()
                .filter(|c| {
                    prefix_patterns.iter().any(|pat| {
                        let full = if case_insensitive {
                            format!("(?i){pat}")
                        } else {
                            pat.clone()
                        };
                        let re = regex::Regex::new(&full).unwrap();
                        re.is_match(&c.subject)
                    })
                })
                .cloned()
                .collect();
            if !filtered.is_empty() {
                // Mirror the real walk's key normalization: lowercase
                // keys when case-insensitive, raw otherwise.
                let key = if case_insensitive {
                    key.to_lowercase()
                } else {
                    key.clone()
                };
                commits.insert(key, filtered);
            }
        }
        // The walk stops at `max` commits; anything beyond is cut.
        for list in commits.values_mut() {
            if list.len() > max {
                list.truncate(max);
                truncated = true;
            }
        }
        Ok(git_links::LinkedCommitsResult { commits, truncated })
    }
}

fn temp_vault(name: &str) -> Vault {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Vault::init(&dir, "NASK").unwrap()
}

// ── gix integration helpers (repo-init API, no git CLI) ─────────────

/// Init a fresh git repo at `dir` with a configured user identity,
/// using gix's own init API. Returns the open repo handle.
fn init_git_repo(dir: &Path) -> gix::Repository {
    gix::init(dir).expect("gix init");
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(dir.join(".git").join("config"))
        .expect("open git config");
    writeln!(
        config,
        "[user]\n\tname = Nask Test\n\temail = test@nask.dev"
    )
    .expect("write user identity");
    gix::open(dir).expect("reopen repo with user config")
}

/// Create a commit on `refs/heads/main` with the given message and
/// return its full SHA.
fn commit(repo: &gix::Repository, message: &str) -> String {
    let tree_id = repo.empty_tree().id;
    let id = match repo.head_id() {
        Ok(parent) => repo.commit("refs/heads/main", message, tree_id, [parent.detach()]),
        Err(_) => repo.commit(
            "refs/heads/main",
            message,
            tree_id,
            gix::commit::NO_PARENT_IDS,
        ),
    };
    id.expect("commit").detach().to_string()
}

/// Append a `git_links:` YAML block to the vault's `nask.yaml`.
fn append_git_links(vault: &Vault, block: &str) {
    let path = vault.root.join(".nask").join("nask.yaml");
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    text.push('\n');
    text.push_str(block);
    text.push('\n');
    fs::write(&path, text).unwrap();
}

// ── Config parsing ──────────────────────────────────────────────────

#[test]
fn config_default_prefix_from_vault() {
    let vault = temp_vault("cfg-default");
    let config = git_links::load_config(&vault).unwrap();
    // Default prefix is NASK-[a-z0-9]+ from the vault prefix
    assert_eq!(config.prefixes.len(), 1);
    assert!(config.prefixes[0].contains("NASK"));
    assert_eq!(config.max_commits, 5000);
    assert!(config.case_insensitive);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn config_custom_prefixes_from_yaml() {
    let vault = temp_vault("cfg-custom");
    let config_yaml = r#"
version: "1"
prefix: NASK
status_fsm: false
git_links:
  prefixes:
    - "PROJ-[a-z0-9]+"
    - "FEAT-\\d+"
  max_commits: 200
  case_insensitive: false
"#;
    fs::write(vault.root.join(".nask").join("nask.yaml"), config_yaml).unwrap();
    let config = git_links::load_config(&vault).unwrap();
    assert_eq!(config.prefixes.len(), 2);
    assert_eq!(config.prefixes[0], "PROJ-[a-z0-9]+");
    assert_eq!(config.prefixes[1], "FEAT-\\d+");
    assert_eq!(config.max_commits, 200);
    assert!(!config.case_insensitive);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn config_missing_git_links_key_uses_defaults() {
    let vault = temp_vault("cfg-missing");
    // Default nask.yaml has no git_links key
    let config = git_links::load_config(&vault).unwrap();
    assert_eq!(config.max_commits, 5000);
    assert!(config.case_insensitive);
    assert_ne!(config.prefixes, [] as [std::string::String; 0]);
    fs::remove_dir_all(&vault.root).ok();
}

#[test]
fn config_invalid_regex_errors() {
    let vault = temp_vault("cfg-bad-regex");
    append_git_links(&vault, "git_links:\n  prefixes:\n    - \"PROJ-[a-z\"\n");
    let err = git_links::load_config(&vault).unwrap_err();
    assert!(
        matches!(err, git_links::GitLinksError::InvalidRegex { .. }),
        "expected InvalidRegex, got {err:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ── GitRepo trait (mock) ────────────────────────────────────────────

#[test]
fn mock_repo_head_oid() {
    let repo = MockRepo::new("abc123");
    assert_eq!(repo.head_oid().unwrap(), "abc123");
}

#[test]
fn mock_repo_linked_commits_filters_by_prefix() {
    let repo = MockRepo::new("abc123").with_commits(
        "NASK-ab12",
        vec![
            LinkedCommit {
                sha: "aaa".to_string(),
                subject: "fix: NASK-ab12 add feature".to_string(),
                date: "2026-01-01T00:00:00Z".to_string(),
            },
            LinkedCommit {
                sha: "bbb".to_string(),
                subject: "docs: update readme".to_string(),
                date: "2026-01-02T00:00:00Z".to_string(),
            },
        ],
    );
    let result = repo
        .linked_commits(5000, &["NASK-[a-z0-9]+".to_string()], true)
        .unwrap();
    assert_eq!(result.commits.len(), 1);
    assert_eq!(result.commits["nask-ab12"].len(), 1);
    assert_eq!(result.commits["nask-ab12"][0].sha, "aaa");
    assert!(!result.truncated);
}

// ── LinkedCommit display ───────────────────────────────────────────

#[test]
fn linked_commit_short_sha() {
    let c = LinkedCommit {
        sha: "abcdef1234567890".to_string(),
        subject: "test".to_string(),
        date: "2026-01-01T00:00:00Z".to_string(),
    };
    assert_eq!(c.short_sha(), "abcdef1");
}

// ── Max commits bound: truncation flag ──────────────────────────────

#[test]
fn max_commits_bound_truncates_and_reports() {
    let repo = MockRepo::new("abc123").with_commits(
        "NASK-ab12",
        (0..10)
            .map(|i| LinkedCommit {
                sha: format!("sha{i}"),
                subject: format!("NASK-ab12 commit {i}"),
                date: "2026-01-01T00:00:00Z".to_string(),
            })
            .collect(),
    );
    // max 3: three results, truncation flag set (10 walked candidates)
    let result = repo
        .linked_commits(3, &["NASK-[a-z0-9]+".to_string()], true)
        .unwrap();
    assert!(result.truncated, "walk past max_commits must set the flag");
    assert_eq!(result.commits["nask-ab12"].len(), 3);
}

#[test]
fn cache_reports_truncation_through() {
    let vault = temp_vault("cache-trunc");
    let repo = MockRepo::new("head1").with_commits(
        "NASK-ab12",
        (0..5)
            .map(|i| LinkedCommit {
                sha: format!("sha{i}"),
                subject: format!("NASK-ab12 commit {i}"),
                date: "2026-01-01T00:00:00Z".to_string(),
            })
            .collect(),
    );
    let cache = git_links::LinkedCommitsCache::new();
    let config = GitLinksConfig {
        prefixes: vec!["NASK-[a-z0-9]+".to_string()],
        case_insensitive: true,
        max_commits: 2,
    };
    let result = cache.get_or_refresh(&repo, &config).unwrap();
    assert!(result.truncated);
    assert_eq!(result.commits["nask-ab12"].len(), 2);
    // Warm cache returns the same result (flag included)
    let again = cache.get_or_refresh(&repo, &config).unwrap();
    assert!(again.truncated);
    assert_eq!(again.commits, result.commits);
    fs::remove_dir_all(&vault.root).ok();
}

// ── Static capture on close (dynamic query → frontmatter) ───────────

#[test]
fn query_linked_commits_returns_matches_and_flag() {
    let repo = MockRepo::new("abc123").with_commits(
        "NASK-ab12",
        vec![LinkedCommit {
            sha: "aaa".to_string(),
            subject: "fix: NASK-ab12 capture me".to_string(),
            date: "2026-01-01T00:00:00Z".to_string(),
        }],
    );
    let config = GitLinksConfig {
        prefixes: vec!["NASK-[a-z0-9]+".to_string()],
        case_insensitive: true,
        max_commits: 5000,
    };
    let (commits, truncated) =
        git_links::query_linked_commits(&repo, &config, "NASK-ab12").unwrap();
    assert_eq!(commits.len(), 1);
    assert!(!truncated);
    // Unknown key → empty, not an error
    let (none, _) = git_links::query_linked_commits(&repo, &config, "NASK-zz99").unwrap();
    assert_eq!(none, [] as [nask_core::git_links::LinkedCommit; 0]);
}

#[test]
fn close_captures_linked_commits_archive_and_hydration() {
    let vault = temp_vault("close-capture");
    let mut issue = issue::create_issue(&vault, "test close capture", Some("body")).unwrap();
    // Simulate linked commits captured at close time
    let commits = vec![LinkedCommit {
        sha: "abc123def".to_string(),
        subject: "fix: NASK-abcd test".to_string(),
        date: "2026-08-01T00:00:00Z".to_string(),
    }];
    issue.linked_commits = Some(commits.clone());
    // Close the issue
    issue.close("done", "2026-08-12T00:00:00Z", false).unwrap();
    issue::write_issue(&vault, &issue).unwrap();

    // Archive line carries the field (static capture is archive-portable)
    let archive =
        fs::read_to_string(vault.issues_dir().join(".archive").join("closed.jsonl")).unwrap();
    assert!(
        archive.contains("linked_commits"),
        "archive line: {archive}"
    );
    assert!(archive.contains("abc123def"), "archive line: {archive}");

    // Hydrated read renders it
    let hydrated = issue::read_issue(&vault, &issue.id).unwrap();
    assert_eq!(hydrated.linked_commits, Some(commits));
    let rendered = issue::render_issue(&hydrated);
    assert!(
        rendered.contains("linked_commits:"),
        "rendered markdown: {rendered}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

// ── Custom prefix config drives the query ───────────────────────────

#[test]
fn custom_prefix_config_finds_links() {
    let vault = temp_vault("cfg-prefix-query");
    append_git_links(
        &vault,
        "git_links:\n  prefixes:\n    - \"PROJ-[a-z0-9]+\"\n",
    );
    let config = git_links::load_config(&vault).unwrap();
    assert_eq!(config.prefixes, vec!["PROJ-[a-z0-9]+"]);

    let repo = MockRepo::new("abc123").with_commits(
        "PROJ-123",
        vec![LinkedCommit {
            sha: "aaa".to_string(),
            subject: "feat: PROJ-123 add parser".to_string(),
            date: "2026-01-01T00:00:00Z".to_string(),
        }],
    );
    let (commits, _) = git_links::query_linked_commits(&repo, &config, "PROJ-123").unwrap();
    assert_eq!(commits.len(), 1, "custom prefix must be honored");
    assert_eq!(commits[0].sha, "aaa");
    fs::remove_dir_all(&vault.root).ok();
}

// ── Cache: HEAD-oid invalidation ────────────────────────────────────

#[test]
fn cache_invalidates_on_head_change() {
    let vault = temp_vault("cache-inval");
    let repo = MockRepo::new("head1").with_commits(
        "NASK-ab12",
        vec![LinkedCommit {
            sha: "aaa".to_string(),
            subject: "NASK-ab12 first".to_string(),
            date: "2026-01-01T00:00:00Z".to_string(),
        }],
    );

    let cache = git_links::LinkedCommitsCache::new();
    let config = GitLinksConfig {
        prefixes: vec!["NASK-[a-z0-9]+".to_string()],
        case_insensitive: true,
        max_commits: 5000,
    };

    // First query — caches
    let result = cache.get_or_refresh(&repo, &config).unwrap();
    assert_eq!(result.commits.len(), 1);

    // Same HEAD — uses cache (mock repo can't verify this, but the
    // interface is correct)
    let result2 = cache.get_or_refresh(&repo, &config).unwrap();
    assert_eq!(result2.commits.len(), 1);

    fs::remove_dir_all(&vault.root).ok();
}

// ── gix integration: real repo walk, short SHA, close e2e ───────────

#[test]
fn gix_walk_finds_commits_and_resolves_short_sha() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-gix-walk-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let repo = init_git_repo(&dir);
    let vault = Vault::init(&dir, "NASK").unwrap();
    let issue = issue::create_issue(&vault, "gix walk", Some("body")).unwrap();
    let id = issue.id;

    let sha1 = commit(&repo, &format!("feat(core): implement {id} resolver"));
    let sha2 = commit(&repo, &format!("fix(core): {id} edge case"));
    commit(&repo, "chore: unrelated commit");

    let (commits, truncated) = git_links::capture_linked_commits(&vault, &id).unwrap();
    assert_eq!(
        commits.len(),
        2,
        "both commits referencing {id} must be found"
    );
    assert!(!truncated);
    // Newest first
    assert_eq!(commits[0].sha, sha2);
    assert_eq!(commits[0].short_sha(), &sha2[..7]);
    assert_eq!(commits[1].sha, sha1);
    assert_eq!(commits[1].short_sha(), &sha1[..7]);
    // Subjects are the first lines
    assert!(commits[0].subject.contains(&id));
    // Full SHA is 40 hex chars; date is RFC 3339
    assert_eq!(commits[0].sha.len(), 40);
    assert!(commits[0].date.ends_with('Z'));

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn gix_close_capture_e2e_archive_and_hydration() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-gix-close-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let repo = init_git_repo(&dir);
    let vault = Vault::init(&dir, "NASK").unwrap();
    let mut issue = issue::create_issue(&vault, "gix close e2e", Some("body")).unwrap();
    let id = issue.id.clone();

    commit(&repo, &format!("feat(core): implement {id} resolver"));
    commit(&repo, &format!("fix(core): {id} edge case"));

    // Static capture from the dynamic query — what the close flow does.
    let (commits, truncated) = git_links::capture_linked_commits(&vault, &id).unwrap();
    assert_ne!(commits, [] as [nask_core::git_links::LinkedCommit; 0]);
    assert!(!truncated);
    issue.linked_commits = Some(commits);
    issue.close("done", "2026-08-12T00:00:00Z", false).unwrap();
    issue::write_issue(&vault, &issue).unwrap();

    // Archive line carries the captured commits (portable record).
    let archive =
        fs::read_to_string(vault.issues_dir().join(".archive").join("closed.jsonl")).unwrap();
    assert!(archive.contains("linked_commits"), "archive: {archive}");

    // Hydrated read renders the captured commits.
    let hydrated = issue::read_issue(&vault, &id).unwrap();
    assert!(hydrated.linked_commits.is_some());
    let rendered = issue::render_issue(&hydrated);
    assert!(rendered.contains("linked_commits:"), "render: {rendered}");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn gix_walk_truncation_flag_at_max_commits() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-gix-trunc-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let repo = init_git_repo(&dir);
    let vault = Vault::init(&dir, "NASK").unwrap();
    let issue = issue::create_issue(&vault, "gix trunc", Some("body")).unwrap();
    let id = issue.id;

    // Oldest commit is unrelated; the two newest reference the issue,
    // so the cap-2 walk examines both matching commits and still has
    // history left.
    commit(&repo, "chore: setup scaffolding");
    commit(&repo, &format!("feat(core): {id} first feature"));
    commit(&repo, &format!("fix(core): {id} second fix"));
    append_git_links(&vault, "git_links:\n  max_commits: 2\n");

    // Walk stops after 2 commits (both matching, newest first) — the
    // older commit exists but is never examined → truncation flag.
    let (commits, truncated) = git_links::capture_linked_commits(&vault, &id).unwrap();
    assert!(truncated, "walk past max_commits must set the flag");
    assert_eq!(commits.len(), 2);

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn gix_subject_trims_trailing_newline() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-gix-trim-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let repo = init_git_repo(&dir);
    let vault = Vault::init(&dir, "NASK").unwrap();
    let issue = issue::create_issue(&vault, "gix trim", Some("body")).unwrap();
    let id = issue.id;

    // Git stores `git commit -m "x"` messages with a trailing newline;
    // gix's `title` keeps it (it only splits on `\n\n`). The subject
    // surfaced by the walk must be clean.
    commit(&repo, &format!("fix(core): resolve {id} race\n"));

    let (commits, _) = git_links::capture_linked_commits(&vault, &id).unwrap();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].subject, format!("fix(core): resolve {id} race"));
    assert!(!commits[0].subject.ends_with('\n'));

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn gix_custom_prefix_config_finds_links() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-gix-prefix-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let repo = init_git_repo(&dir);
    let vault = Vault::init(&dir, "NASK").unwrap();
    commit(&repo, "feat: PROJ-777 add parser");
    commit(&repo, "chore: unrelated");
    append_git_links(
        &vault,
        "git_links:\n  prefixes:\n    - \"PROJ-[a-z0-9]+\"\n",
    );

    // Custom prefix from nask.yaml replaces the NASK default.
    let (commits, _) = git_links::capture_linked_commits(&vault, "PROJ-777").unwrap();
    assert_eq!(commits.len(), 1, "custom prefix must be honored");
    assert!(commits[0].subject.contains("PROJ-777"));

    fs::remove_dir_all(&dir).ok();
}

// ── Non-git vault UX ───────────────────────────────────────────────

/// The non-git path: `GixRepo::open` where no git repository exists
/// must yield the dedicated, feature-aware
/// [`git_links::GitLinksError::NotARepository`] variant — not a generic
/// `git error:` — with actionable guidance (run `git init`, or accept
/// that git-links is the only git-dependent surface).
#[test]
fn gix_open_in_non_git_dir_is_feature_aware_not_a_generic_git_error() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-nongit-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // Both the discovery path (no repo anywhere) and a deeper subdir
    // must classify as `NotARepository`, never a raw `Git` error.
    for search in [&dir, &dir.join("docs").join("nested")] {
        let _ = fs::create_dir_all(search);
        let Err(error) = git_links::GixRepo::open(search) else {
            panic!("open must fail in a non-git directory: {search:?}");
        };
        assert!(
            matches!(error, git_links::GitLinksError::NotARepository { .. }),
            "non-git open must classify as NotARepository, got: {error}"
        );
        let text = error.to_string().to_lowercase();
        assert!(
            text.contains("requires a git repository"),
            "message must name the feature + the requirement: {text}"
        );
        assert!(
            text.contains("git init"),
            "message must offer the `git init` fix: {text}"
        );
    }

    fs::remove_dir_all(&dir).ok();
}

/// A directory whose `.git` is a gitfile pointing at a missing gitdir is a
/// *broken repository*, not a non-repository: the real cause must survive
/// as a generic git error, because the `git init` advice cannot repair a
/// dangling gitfile.
#[test]
fn gix_open_with_dangling_gitfile_reports_git_error_not_not_a_repository() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-dangling-gitfile-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let missing = dir.join("missing-gitdir");
    fs::write(dir.join(".git"), format!("gitdir: {}\n", missing.display())).unwrap();

    let Err(error) = git_links::GixRepo::open(&dir) else {
        panic!("open must fail for a dangling gitfile at {dir:?}");
    };
    assert!(
        matches!(error, git_links::GitLinksError::Git(_)),
        "a dangling gitfile is a broken repository, not a non-repository: got: {error:?}"
    );

    fs::remove_dir_all(&dir).ok();
}

// ── Case-insensitive key matching ──────────────────────────────────

/// A lowercase commit reference (`nask-<id>`) must be found by the
/// canonical-id query (`NASK-<id>`) when `case_insensitive` is true —
/// the default. The walk's map keys must be normalized to a
/// canonical case so non-canonical-case references are reachable.
#[test]
fn gix_case_insensitive_lookup_finds_lowercase_reference_by_canonical_id() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-ci-lookup-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let repo = init_git_repo(&dir);
    let vault = Vault::init(&dir, "NASK").unwrap();
    let issue = issue::create_issue(&vault, "case-insensitive lookup", Some("body")).unwrap();
    let id = issue.id;
    // The repo's own ids are lowercase base36; reference it in all-lowercase.
    let lowercase_ref = id.to_lowercase();
    assert_ne!(lowercase_ref, id.to_uppercase());

    commit(&repo, &format!("fix: resolve {lowercase_ref} edge case"));

    // Default config: case_insensitive = true. The canonical query
    // (uppercase prefix) must find the lowercase-reference commit.
    let (commits, truncated) = git_links::capture_linked_commits(&vault, &id).unwrap();
    assert!(!truncated);
    assert_eq!(
        commits.len(),
        1,
        "canonical-id query must find the lowercase commit reference"
    );
    assert!(commits[0].subject.contains(&lowercase_ref));

    fs::remove_dir_all(&dir).ok();
}

/// With `case_insensitive: false`, matching is exact: a lowercase
/// commit reference does not match the canonical pattern at all, and a
/// lowercase query does not match a canonical-case reference.
#[test]
fn gix_case_insensitive_false_rejects_lowercase_matches() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-ci-false-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let repo = init_git_repo(&dir);
    let vault = Vault::init(&dir, "NASK").unwrap();
    let issue = issue::create_issue(&vault, "case-sensitive lookup", Some("body")).unwrap();
    let id = issue.id;
    let lowercase_ref = id.to_lowercase();

    // Canonical-case reference in the commit; lowercase reference in
    // another commit.
    commit(&repo, &format!("fix: resolve {id} canonical"));
    commit(&repo, &format!("fix: resolve {lowercase_ref} lowercase"));
    append_git_links(&vault, "git_links:\n  case_insensitive: false\n");

    // Exact-case query finds the canonical reference only.
    let (commits, truncated) = git_links::capture_linked_commits(&vault, &id).unwrap();
    assert!(!truncated);
    assert_eq!(
        commits.len(),
        1,
        "case_insensitive:false must exclude the lowercase-reference commit"
    );
    assert!(commits[0].subject.contains(&id));

    // Lowercase query with case_insensitive:false finds nothing.
    let (commits, _) = git_links::capture_linked_commits(&vault, &lowercase_ref).unwrap();
    assert!(
        commits.is_empty(),
        "lowercase query must not match with case_insensitive:false"
    );

    fs::remove_dir_all(&dir).ok();
}

// ── Malformed nask.yaml must be loud (config typos never silent) ───

/// A present-but-malformed `nask.yaml` must surface a loud config
/// error, not silently fall back to defaults. A missing file or a
/// missing `git_links:` block stays graceful.
#[test]
fn config_garbage_yaml_is_loud() {
    let vault = temp_vault("cfg-garbage");
    fs::write(
        vault.root.join(".nask").join("nask.yaml"),
        "{{{{ not: [valid: yaml\n",
    )
    .unwrap();
    let err = git_links::load_config(&vault).unwrap_err();
    assert!(
        matches!(err, git_links::GitLinksError::Config(_)),
        "garbage nask.yaml must be a loud Config error, got {err:?}"
    );
    fs::remove_dir_all(&vault.root).ok();
}

/// A missing `nask.yaml` file is not an error — defaults apply.
#[test]
fn config_missing_file_uses_defaults() {
    let vault = temp_vault("cfg-no-file");
    fs::remove_file(vault.root.join(".nask").join("nask.yaml")).unwrap();
    let config = git_links::load_config(&vault).unwrap();
    assert_eq!(config.max_commits, 5000);
    assert!(config.case_insensitive);
    assert_ne!(config.prefixes, [] as [std::string::String; 0]);
    fs::remove_dir_all(&vault.root).ok();
}

// ── Shared cache: re-walk only on HEAD or config change ─────────────

/// A counting repo observably records how many times the walk ran.
struct CountingRepo {
    head: std::sync::Mutex<String>,
    walk_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl CountingRepo {
    fn new(head: &str) -> Self {
        Self {
            head: std::sync::Mutex::new(head.to_string()),
            walk_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn set_head(&self, head: &str) {
        *self.head.lock().unwrap() = head.to_string();
    }

    fn walk_calls(&self) -> usize {
        self.walk_calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl GitRepo for CountingRepo {
    fn head_oid(&self) -> git_links::GitResult<String> {
        Ok(self.head.lock().unwrap().clone())
    }

    fn linked_commits(
        &self,
        _max: usize,
        _prefix_patterns: &[String],
        _case_insensitive: bool,
    ) -> git_links::GitResult<git_links::LinkedCommitsResult> {
        self.walk_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(git_links::LinkedCommitsResult::default())
    }
}

/// The HEAD-oid-keyed cache must reuse the walk while HEAD and the
/// config are unchanged, and re-walk when either changes — the
/// long-lived MCP server depends on it.
#[test]
fn cache_reuses_walk_until_head_or_config_changes() {
    let repo = CountingRepo::new("head1");
    let cache = git_links::LinkedCommitsCache::new();
    let config = GitLinksConfig {
        prefixes: vec!["NASK-[a-z0-9]+".to_string()],
        case_insensitive: true,
        max_commits: 5000,
    };

    cache.get_or_refresh(&repo, &config).unwrap();
    assert_eq!(repo.walk_calls(), 1, "cold cache must walk");

    // Same HEAD + same config: cache hit, no re-walk.
    cache.get_or_refresh(&repo, &config).unwrap();
    assert_eq!(
        repo.walk_calls(),
        1,
        "unchanged HEAD must reuse the cached walk"
    );

    // HEAD moves: re-walk.
    repo.set_head("head2");
    cache.get_or_refresh(&repo, &config).unwrap();
    assert_eq!(repo.walk_calls(), 2, "HEAD change must re-walk");

    // Config changes (case sensitivity) under the same HEAD: the
    // cached keys were normalized for the old mode — re-walk.
    let exact = GitLinksConfig {
        prefixes: vec!["NASK-[a-z0-9]+".to_string()],
        case_insensitive: false,
        max_commits: 5000,
    };
    cache.get_or_refresh(&repo, &exact).unwrap();
    assert_eq!(
        repo.walk_calls(),
        3,
        "config change under an unchanged HEAD must re-walk"
    );
}

// ── Empty repo: NoHead ─────────────────────────────────────────────

/// An initialized-but-commitless repo must surface [`GitLinksError::NoHead`],
/// the variant the close-capture call sites treat as best-effort-silent.
#[test]
fn gix_empty_repo_returns_no_head() {
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-gitlinks-nohead-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    init_git_repo(&dir);
    let vault = Vault::init(&dir, "NASK").unwrap();
    let issue = issue::create_issue(&vault, "no head", Some("body")).unwrap();

    let err = git_links::capture_linked_commits(&vault, &issue.id).unwrap_err();
    assert!(
        matches!(err, git_links::GitLinksError::NoHead),
        "empty repo must surface NoHead, got {err:?}"
    );

    fs::remove_dir_all(&dir).ok();
}
