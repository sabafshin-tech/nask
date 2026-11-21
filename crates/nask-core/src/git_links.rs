// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Git issue linking: dynamic pull (gix revwalk) with HEAD-oid-keyed
//! in-memory cache, static capture (`linked_commits` frontmatter) on
//! `issue close`, and `issuePrefixes`-style commit-message parsing.
//!
//! # Architecture
//!
//! - [`GitRepo`] trait abstracts the git backend (gix v1, swappable).
//! - [`GixRepo`] is the gix implementation — opens a repo,
//!   resolves HEAD, walks commits from HEAD, decodes messages, and
//!   regex-matches issue keys.
//! - [`LinkedCommitsCache`] is a HEAD-oid-keyed in-memory cache that
//!   re-walks only when HEAD changes.
//! - [`LinkedCommit`] is the structured result: `{sha, subject, date}`.
//! - [`LinkedCommitsResult`] carries the walk's key → commits map plus
//!   a truncation flag, so a `max_commits`-bounded walk can never
//!   truncate silently.
//! - [`GitLinksConfig`] holds the vault's `git_links:` configuration
//!   (prefixes, case sensitivity, `max_commits` bound).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use regex::Regex;
use serde::Deserialize;
use thiserror::Error;

use crate::vault::DEFAULT_PREFIX;
use crate::vault::Vault;

use gix::bstr::ByteSlice;

// ── Errors ──────────────────────────────────────────────────────────

/// Errors from git linking operations.
#[derive(Debug, Error)]
pub enum GitLinksError {
    /// The git repository could not be opened or accessed.
    #[error("git error: {0}")]
    Git(#[from] Box<dyn std::error::Error + Send + Sync>),
    /// The vault config is malformed.
    #[error("config error: {0}")]
    Config(String),
    /// A regex pattern in the config failed to compile.
    #[error("invalid regex pattern '{pattern}': {error}")]
    InvalidRegex {
        /// The raw pattern string.
        pattern: String,
        /// The regex compilation error.
        error: String,
    },
    /// The vault is not inside a git repository, but git issue linking
    /// requires one (the dynamic walk reads commit history). Loud and
    /// actionable: the message names the feature, the
    /// requirement, and the fixes — run `git init`, or rely on the
    /// degraded mode where only the git-links surface is affected
    /// (close-time capture is skipped). Match/truncation tuning is the
    /// `git_links:` config block's job (`prefixes`, `case_insensitive`,
    /// `max_commits`).
    #[error(
        "git issue linking requires a git repository (it walks commit history) — run `git init` \
         at or above {search} to enable it, or rely on the degraded mode: the rest of the vault \
         works without git and close-time linked-commits capture is skipped. Matching is \
         configured by the `git_links:` block in .nask/nask.yaml"
    )]
    NotARepository {
        /// The directory where git discovery started (the vault root).
        search: PathBuf,
    },
    /// The git repository has no HEAD (empty repo, no commits yet).
    #[error("no HEAD reference found (empty repository?)")]
    NoHead,
}

/// Convenience alias for git link results.
pub type GitResult<T> = Result<T, GitLinksError>;

// ── LinkedCommit ────────────────────────────────────────────────────

/// A commit linked to an issue, as surfaced in `issue links` output
/// and stored in the `linked_commits` frontmatter field on close.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct LinkedCommit {
    /// Full SHA (40 hex chars).
    pub sha: String,
    /// The commit subject (first line of the message).
    pub subject: String,
    /// The author date in RFC 3339.
    pub date: String,
}

impl LinkedCommit {
    /// The first 7 characters of the SHA (GitHub-style short SHA).
    #[must_use]
    pub fn short_sha(&self) -> &str {
        &self.sha[..self.sha.len().min(7)]
    }
}

// ── LinkedCommitsResult ─────────────────────────────────────────────

/// The result of a linked-commits walk: the key → commits map plus a
/// truncation flag. `truncated` is `true` when the walk stopped at
/// `max_commits` before exhausting history — callers surface a
/// warning (CLI stderr / MCP result flag) so silent truncation is
/// impossible.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkedCommitsResult {
    /// Matched commits per issue key, newest first.
    pub commits: HashMap<String, Vec<LinkedCommit>>,
    /// True when the walk was truncated at `max_commits`: the
    /// results may be incomplete.
    pub truncated: bool,
}

// ── GitLinksConfig ──────────────────────────────────────────────────

/// Configuration for git issue linking, read from the `git_links:`
/// block in `nask.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLinksConfig {
    /// Regex patterns for issue key prefixes (e.g. the vault-prefix
    /// default `{DEFAULT_PREFIX}-[a-z0-9]+`).
    /// Default: `["<vault-prefix>-[a-z0-9]+"]`.
    pub prefixes: Vec<String>,
    /// Whether prefix matching is case-insensitive.
    /// Default: `true`.
    pub case_insensitive: bool,
    /// Maximum number of commits to walk before truncating with a
    /// warning. Default: 5000.
    pub max_commits: usize,
}

impl Default for GitLinksConfig {
    fn default() -> Self {
        Self {
            prefixes: vec![format!("{DEFAULT_PREFIX}-[a-z0-9]+")],
            case_insensitive: true,
            max_commits: 5000,
        }
    }
}

/// The deserialization shape of the `git_links:` YAML block.
/// Separate from [`GitLinksConfig`] so serde defaults can differ
/// from the Rust defaults.
#[derive(Debug, Deserialize)]
struct GitLinksYaml {
    #[serde(default)]
    prefixes: Option<Vec<String>>,
    #[serde(default)]
    case_insensitive: Option<bool>,
    #[serde(default)]
    max_commits: Option<usize>,
}

/// Load git links config from the vault's `nask.yaml`. Returns
/// defaults when the `git_links:` key is absent or the config file
/// doesn't exist. A present-but-malformed `nask.yaml` (or an
/// unreadable file) is a loud [`GitLinksError::Config`] error —
/// config typos must not pass silently.
///
/// # Errors
///
/// [`GitLinksError::Config`] when the YAML is malformed or the file
/// cannot be read (other than missing).
/// [`GitLinksError::InvalidRegex`] when a prefix pattern fails to
/// compile as a regex.
pub fn load_config(vault: &Vault) -> GitResult<GitLinksConfig> {
    let nask_yaml = vault.root.join(".nask").join("nask.yaml");
    let source = nask_yaml.display().to_string();
    let text = match std::fs::read_to_string(&nask_yaml) {
        Ok(text) => text,
        // No config file: defaults, not an error.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(GitLinksConfig::default_for_prefix(&vault.prefix));
        }
        // Present but unreadable: loud.
        Err(e) => {
            return Err(GitLinksError::Config(format!("cannot read {source}: {e}")));
        }
    };
    load_config_text(&text, &vault.prefix, &source)
}

/// Parse git-links config from `nask.yaml` TEXT — the candidate-validation
/// seam: [`load_config`] reads the file and delegates here,
/// and the config validator runs this on the proposed candidate so a
/// `git_links` value the loader would reject can never be written.
///
/// `source` is the display label error messages name (the file path for
/// the file-backed call).
///
/// # Errors
///
/// [`GitLinksError::Config`] when the YAML is malformed or the
/// `git_links:` shape is wrong; [`GitLinksError::InvalidRegex`] when a
/// prefix pattern fails to compile as a regex.
pub fn load_config_text(text: &str, prefix: &str, source: &str) -> GitResult<GitLinksConfig> {
    let root: serde_yaml::Value = serde_yaml::from_str(text)
        .map_err(|e| GitLinksError::Config(format!("malformed {source}: {e}")))?;
    // An empty file or `---` document is "no config" — defaults. A
    // top-level scalar/list is garbage for nask's mapping shape: loud.
    if !matches!(
        &root,
        serde_yaml::Value::Mapping(_) | serde_yaml::Value::Null
    ) {
        return Err(GitLinksError::Config(format!(
            "malformed {source}: expected a top-level mapping"
        )));
    }

    let raw = match root.get("git_links") {
        Some(v) => serde_yaml::from_value::<GitLinksYaml>(v.clone())
            .map_err(|e| GitLinksError::Config(format!("invalid git_links config: {e}")))?,
        None => return Ok(GitLinksConfig::default_for_prefix(prefix)),
    };

    let prefixes = raw
        .prefixes
        .unwrap_or_else(|| vec![format!("{prefix}-[a-z0-9]+")]);

    // Validate each prefix compiles as a regex.
    for pat in &prefixes {
        let full = if raw.case_insensitive.unwrap_or(true) {
            format!("(?i){pat}")
        } else {
            pat.clone()
        };
        Regex::new(&full).map_err(|e| GitLinksError::InvalidRegex {
            pattern: pat.clone(),
            error: e.to_string(),
        })?;
    }

    Ok(GitLinksConfig {
        prefixes,
        case_insensitive: raw.case_insensitive.unwrap_or(true),
        max_commits: raw.max_commits.unwrap_or(5000),
    })
}

impl GitLinksConfig {
    /// Build default config with the vault's actual prefix.
    #[must_use]
    pub fn default_for_prefix(prefix: &str) -> Self {
        Self {
            prefixes: vec![format!("{prefix}-[a-z0-9]+")],
            case_insensitive: true,
            max_commits: 5000,
        }
    }
}

// ── GitRepo trait ───────────────────────────────────────────────────

/// Abstraction over a git repository backend. The gix implementation
/// is the v1 backend; a git-CLI or git2 backend could swap in behind
/// this trait.
pub trait GitRepo {
    /// Return the full SHA of HEAD (40 hex chars), or
    /// [`GitLinksError::NoHead`] for an empty repo.
    ///
    /// # Errors
    ///
    /// [`GitLinksError::NoHead`] when the repo has no commits.
    /// [`GitLinksError::Git`] on I/O or other git-level errors.
    fn head_oid(&self) -> GitResult<String>;

    /// Walk commits from HEAD (newest first), decode each message,
    /// regex-match against `prefix_patterns`, and return a
    /// [`LinkedCommitsResult`] mapping each matched key to its list of
    /// [`LinkedCommit`]s. When `case_insensitive` is true, the
    /// patterns match case-insensitively and the map keys are
    /// normalized to lowercase (so a canonical-case query finds
    /// non-canonical-case references); when false, matching and keys
    /// are exact. The walk stops after `max` commits; when history
    /// extends past that bound, the result's `truncated` flag is set
    /// (the caller surfaces a warning).
    ///
    /// # Errors
    ///
    /// [`GitLinksError::NoHead`] when the repo has no commits.
    /// [`GitLinksError::Git`] on I/O or other git-level errors.
    fn linked_commits(
        &self,
        max: usize,
        prefix_patterns: &[String],
        case_insensitive: bool,
    ) -> GitResult<LinkedCommitsResult>;
}

// ── GixRepo ─────────────────────────────────────────────────────────

/// The gix (gitoxide) implementation of [`GitRepo`].
pub struct GixRepo {
    repo: gix::Repository,
    /// The path where the repo was opened (for diagnostics).
    _path: PathBuf,
}

impl GixRepo {
    /// Open a git repository at `path` (or any parent directory).
    ///
    /// # Errors
    ///
    /// [`GitLinksError::NotARepository`] when no git repository exists
    /// at `path` or any ancestor (the feature-aware non-git path);
    /// [`GitLinksError::Git`] on other open failures.
    pub fn open(path: &Path) -> GitResult<Self> {
        let repo = gix::discover(path).map_err(|e| classify_discover_error(path, e))?;
        Ok(Self {
            repo,
            _path: path.to_path_buf(),
        })
    }
}

/// Map a `gix::discover` failure onto the feature-aware taxonomy.
///
/// The three explicit no-repository verdicts become
/// [`GitLinksError::NotARepository`] (the only actionable reading is
/// "run `git init`/accept degraded"), while every other discovery or
/// open failure keeps its real cause as a generic [`GitLinksError::Git`].
/// The verdict is matched on the typed [`gix::discover::upwards::Error`]
/// rather than on `is_not_found()`, which is true for any `NotFound` leaf
/// and would also reclassify an unreadable repository and a missing
/// working directory.
///
/// gix's upward probe drops the error of a `.git` entry it cannot open
/// and keeps ascending, so a repository marker that exists but is broken
/// (a dangling gitfile left by a pruned worktree or a removed submodule)
/// survives as the generic no-repository verdict. Re-probing the marker
/// recovers that cause: `git init` cannot repair it, so it must not be
/// reported as a non-repository.
fn classify_discover_error(search: &Path, error: gix::Error) -> GitLinksError {
    if !is_missing_repository(&error) {
        return GitLinksError::Git(Box::new(error));
    }
    if let Some(cause) = unopenable_repository_marker(search) {
        return GitLinksError::Git(Box::new(cause));
    }
    GitLinksError::NotARepository {
        search: search.to_path_buf(),
    }
}

/// `true` when the discovery verdict is one of the three explicit
/// no-repository outcomes.
fn is_missing_repository(error: &gix::Error) -> bool {
    error
        .downcast_any_ref::<gix::discover::upwards::Error>()
        .is_some_and(|verdict| {
            matches!(
                verdict,
                gix::discover::upwards::Error::NoGitRepository { .. }
                    | gix::discover::upwards::Error::NoGitRepositoryWithinCeiling { .. }
                    | gix::discover::upwards::Error::NoGitRepositoryWithinFs { .. }
            )
        })
}

/// The error `gix::open` reports for the first `.git` entry at or above
/// `search` that exists but cannot be opened.
fn unopenable_repository_marker(search: &Path) -> Option<gix::Error> {
    let start = std::path::absolute(search).unwrap_or_else(|_| search.to_path_buf());
    for directory in start.ancestors() {
        if std::fs::symlink_metadata(directory.join(".git")).is_err() {
            continue;
        }
        return gix::open(directory).err();
    }
    None
}

impl GitRepo for GixRepo {
    fn head_oid(&self) -> GitResult<String> {
        let head = self
            .repo
            .head()
            .map_err(|e| GitLinksError::Git(Box::new(e)))?;
        // `Head::id` is `None` for an unborn HEAD (freshly initialized
        // repo, no commits) — the constructed NoHead path.
        let id = head.id().ok_or(GitLinksError::NoHead)?;
        Ok(id.detach().to_string())
    }

    fn linked_commits(
        &self,
        max: usize,
        prefix_patterns: &[String],
        case_insensitive: bool,
    ) -> GitResult<LinkedCommitsResult> {
        let head_oid = self.head_oid()?;

        // Build the regex from the prefix patterns; `(?i:)` only when
        // the config asked for case-insensitive matching.
        let patterns: Vec<String> = prefix_patterns
            .iter()
            .map(|p| {
                if case_insensitive {
                    format!("(?i:{p})")
                } else {
                    p.clone()
                }
            })
            .collect();
        let joined = patterns.join("|");
        let re = Regex::new(&joined).map_err(|e| GitLinksError::InvalidRegex {
            pattern: joined,
            error: e.to_string(),
        })?;

        let mut commits: HashMap<String, Vec<LinkedCommit>> = HashMap::new();

        let oid = head_oid
            .parse::<gix::ObjectId>()
            .map_err(|e| GitLinksError::Git(format!("invalid HEAD oid: {e}").into()))?;

        // Walk commits from HEAD, newest first.
        let walk = self
            .repo
            .rev_walk(Some(oid))
            .all()
            .map_err(|e| GitLinksError::Git(Box::new(e)))?;

        // Stop after `max` commits. When history extends past the
        // bound, set `truncated` — the caller surfaces a warning.
        let mut truncated = false;
        for (walked, commit_info) in walk.into_iter().enumerate() {
            if walked >= max {
                truncated = true;
                break;
            }

            let Ok(info) = commit_info else {
                continue;
            };

            let id = info.id();
            let Ok(obj) = self.repo.find_object(id) else {
                continue;
            };
            let Ok(commit) = obj.try_into_commit() else {
                continue;
            };

            // Build the full commit message: subject + "\n\n" + body
            let Ok(msg) = commit.message() else {
                continue;
            };
            let full_message = {
                let title = msg.title.to_str_lossy();
                if let Some(body) = msg.body {
                    format!("{title}\n\n{}", body.to_str_lossy())
                } else {
                    title.into_owned()
                }
            };

            // Extract matching issue keys from the full message. Keys
            // are normalized to a canonical case when case-insensitive
            // matching is on (lowercase), so the query path can look up
            // by a normalized id and find non-canonical-case references
            // (e.g. a commit referencing the key in all-lowercase is
            // found by the canonical-case query).
            let keys: Vec<String> = {
                let mut seen = std::collections::HashSet::new();
                re.find_iter(&full_message)
                    .map(|m| {
                        if case_insensitive {
                            m.as_str().to_lowercase()
                        } else {
                            m.as_str().to_string()
                        }
                    })
                    .filter(|k| seen.insert(k.clone()))
                    .collect()
            };

            if keys.is_empty() {
                continue;
            }

            // Git stores `git commit -m "x"` messages with a trailing
            // newline and gix's `title` keeps it (it only splits on
            // `\n\n`) — trim so the surfaced subject is clean.
            let subject = msg.title.to_str_lossy().trim().to_string();
            let date = commit
                .author()
                .ok()
                .and_then(|a| a.time().ok())
                .and_then(|t| chrono::DateTime::from_timestamp(t.seconds, 0))
                .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                .unwrap_or_default();

            let lc = LinkedCommit {
                sha: id.to_string(),
                subject,
                date,
            };

            for key in keys {
                commits.entry(key).or_default().push(lc.clone());
            }
        }

        Ok(LinkedCommitsResult { commits, truncated })
    }
}

// ── LinkedCommitsCache ──────────────────────────────────────────────

/// A HEAD-oid-keyed in-memory cache for linked commits. Re-walks only
/// when `HEAD` changes — correct, never stale, no TTL needed. The
/// config (prefixes, case sensitivity, `max_commits`) is part of the
/// cache key too: each of them changes the walk's output (key
/// normalization, matching, truncation), so a config change under an
/// unchanged HEAD must re-walk instead of serving mismatched keys.
///
/// One cache must be held per long-lived process (the MCP server) —
/// building a fresh cache per call makes it inert. The CLI is
/// single-shot per invocation, so it uses a fresh cache by design.
/// The cache key: the HEAD oid plus the config dimensions that change
/// the walk's output (prefixes, case sensitivity, `max_commits`).
type CacheKey = (String, Vec<String>, bool, usize);

/// A HEAD-oid-keyed in-memory cache for linked commits. Re-walks only
/// when `HEAD` changes — correct, never stale, no TTL needed. The
/// config (prefixes, case sensitivity, `max_commits`) is part of the
/// cache key too: each of them changes the walk's output (key
/// normalization, matching, truncation), so a config change under an
/// unchanged HEAD must re-walk instead of serving mismatched keys.
///
/// One cache must be held per long-lived process (the MCP server) —
/// building a fresh cache per call makes it inert. The CLI is
/// single-shot per invocation, so it uses a fresh cache by design.
pub struct LinkedCommitsCache {
    /// The last cache key. `None` means the cache is cold.
    last_key: Mutex<Option<CacheKey>>,
    /// The cached walk result: issue key → list of linked commits,
    /// plus the truncation flag (surfaced on cache hits too).
    cache: Mutex<LinkedCommitsResult>,
}

impl LinkedCommitsCache {
    /// Create a new, cold cache.
    #[must_use]
    pub fn new() -> Self {
        Self {
            last_key: Mutex::new(None),
            cache: Mutex::new(LinkedCommitsResult::default()),
        }
    }

    /// Get linked commits for all keys, refreshing from the repo when
    /// HEAD has changed, the config has changed, or the cache is cold.
    ///
    /// # Errors
    ///
    /// Propagates errors from the underlying [`GitRepo`].
    pub fn get_or_refresh(
        &self,
        repo: &impl GitRepo,
        config: &GitLinksConfig,
    ) -> GitResult<LinkedCommitsResult> {
        let current_head = repo.head_oid()?;
        let key = (
            current_head,
            config.prefixes.clone(),
            config.case_insensitive,
            config.max_commits,
        );
        {
            let last = self
                .last_key
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if last.as_ref() == Some(&key) {
                // Cache hit — the flag rides along, so warm reads
                // still surface truncation.
                let cache = self
                    .cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                return Ok(cache.clone());
            }
        }

        // Cache miss — refresh (the walk honors `max_commits` and
        // reports its own truncation).
        let result = repo.linked_commits(
            config.max_commits,
            &config.prefixes,
            config.case_insensitive,
        )?;

        {
            let mut last = self
                .last_key
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *last = Some(key);
            *cache = result.clone();
        }

        Ok(result)
    }
}

impl Default for LinkedCommitsCache {
    fn default() -> Self {
        Self::new()
    }
}

// ── Query helpers ──────────────────────────std::sync::PoisonError::into_inner───────

/// Look up one issue key in a walk result, normalizing the query key
/// the same way the walk normalized its map keys: lowercase when
/// `case_insensitive`, exact otherwise.
fn lookup_in_result(
    result: &LinkedCommitsResult,
    config: &GitLinksConfig,
    id: &str,
) -> Vec<LinkedCommit> {
    let key = if config.case_insensitive {
        id.to_lowercase()
    } else {
        id.to_string()
    };
    result.commits.get(&key).cloned().unwrap_or_default()
}

/// Queries the linked commits for one issue key through a fresh cache.
/// Returns the commits (newest first) and the walk's truncation flag.
///
/// # Errors
///
/// Propagates errors from the underlying [`GitRepo`].
pub fn query_linked_commits(
    repo: &impl GitRepo,
    config: &GitLinksConfig,
    id: &str,
) -> GitResult<(Vec<LinkedCommit>, bool)> {
    let cache = LinkedCommitsCache::new();
    let result = cache.get_or_refresh(repo, config)?;
    Ok((lookup_in_result(&result, config, id), result.truncated))
}

/// Query the linked commits for one issue key through a shared,
/// long-lived cache — the MCP-server path. Repeated queries with an
/// unchanged HEAD (and config) reuse the walk; a fresh cache per call
/// would make the cache inert.
///
/// # Errors
///
/// Propagates errors from the underlying [`GitRepo`].
pub fn query_linked_commits_cached(
    repo: &impl GitRepo,
    config: &GitLinksConfig,
    cache: &LinkedCommitsCache,
    id: &str,
) -> GitResult<(Vec<LinkedCommit>, bool)> {
    let result = cache.get_or_refresh(repo, config)?;
    Ok((lookup_in_result(&result, config, id), result.truncated))
}

/// Capture the linked commits for one issue id from the vault's git
/// repository: loads the `git_links:` config from `nask.yaml`
/// (custom prefixes take effect), opens the repo via gix, and queries
/// the dynamic walk through a fresh cache. Returns the commits
/// (newest first) and the truncation flag. This is the static-capture
/// hook the close flow calls before writing — the archived record
/// then carries the commits for portability.
///
/// A fresh cache per call is the CLI contract: a CLI invocation is
/// single-shot, so a shared cache would never see a second query.
/// Long-lived processes (the MCP server) use
/// [`capture_linked_commits_cached`] instead.
///
/// # Errors
///
/// [`GitLinksError::Config`] / [`GitLinksError::InvalidRegex`] on a
/// malformed `git_links:` block; [`GitLinksError::NotARepository`] when
/// the vault root is not inside a git repository (the feature-aware
/// non-git path); [`GitLinksError::Git`] on other open
/// failures; [`GitLinksError::NoHead`] for a repo without commits.
/// Callers treat these as non-fatal (static capture is best-effort).
pub fn capture_linked_commits(vault: &Vault, id: &str) -> GitResult<(Vec<LinkedCommit>, bool)> {
    let config = load_config(vault)?;
    let repo = GixRepo::open(&vault.root)?;
    query_linked_commits(&repo, &config, id)
}

/// [`capture_linked_commits`] through a shared cache — the MCP-server
/// path. One cache per server/vault reuses the walk across tool calls
/// while HEAD is unchanged.
///
/// # Errors
///
/// Same as [`capture_linked_commits`].
pub fn capture_linked_commits_cached(
    vault: &Vault,
    id: &str,
    cache: &LinkedCommitsCache,
) -> GitResult<(Vec<LinkedCommit>, bool)> {
    let config = load_config(vault)?;
    let repo = GixRepo::open(&vault.root)?;
    query_linked_commits_cached(&repo, &config, cache, id)
}
