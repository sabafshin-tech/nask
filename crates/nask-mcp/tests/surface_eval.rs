// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: Apache-2.0

//! Surface-eval harness: selection-quality metrics + tools/list byte bill +
//! baseline goldens.
//!
//! Contract: the committed files under `tests/surface_eval/` are the golden
//! record of the surface's selection quality, measured mechanically
//! (zero-LLM, fast, in-process). Three instruments, one test each:
//!
//! 1. `manifest_is_wellformed` — the 44-case eval manifest is internally
//!    consistent: verbs from the closed lexicon, classes partitioned into
//!    core/probe, every expected tool resolvable live (or via `op_map.toml`
//!    post-fold), params keys within the target's live properties, and
//!    `<id>/<path>` references grounded in the committed fixture vault.
//! 2. `registry_bill_matches_baseline` — the UTF-8 byte bill of the compact
//!    `serde_json` of the full tool-record array from the REAL registry walk
//!    (`NaskServer::tool_router().list_all()`), plus per-tool derived fields
//!    and pairwise nsim/dsim/ssim components persisted into `baseline/
//!    registry.json` for re-analysis WITHOUT regeneration. Bill and
//!    content drift between stages is REPORTED (finding-style), never
//!    failed: a drift may be a deliberate fold landing. Byte-exact content
//!    freezing remains `surface_snapshots.rs`' job.
//! 3. `eval_metrics_match_baseline` — recomputed SDR / AR / MGR /
//!    `P_flag` / meanC against `baseline/metrics.json`. Unlike the bill,
//!    metric drift FAILS here, naming the drifted signals, the per-case
//!    outcome diffs, and the top confusable-pair movers; a deliberate
//!    change regenerates with `UPDATE_BASELINE=1` and reviews the diff.
//!    Expected-range fields recorded beside every measured value are the
//!    advisory expectations (findings inputs, never
//!    automatic triggers).
//!
//! Confusability rule: flag a pair iff
//! `dsim >= 0.25 AND nsim >= 0.5` — a conjunction; `ssim` is computed and
//! persisted but does NOT flag. Descriptions embed TF-IDF cosine over the
//! committed `stopwords.txt` (function words + {mcp,cli,tool,nask}), words
//! of >= 3 chars, one trailing-`s` strip. The byte bill is authoritative;
//! `tokens_est = ceil(bytes/4)` is recorded as a labeled approximation.
//!
//! Fixture policy: `fixtures/vault/` holds committed deterministic vault
//! content (NO RNG — the fixture bytes ARE the seed), copied into a fresh
//! temp vault at test start via the house `temp_vault()` pattern. Fixture
//! conformance is its own gate: every committed file's `## Comments`
//! section must parse with the canonical comment reader
//! (`fixture_comment_sections_parse`) — a stale thread shape fails the
//! suite instead of slipping past the existence-only grounding checks.
//!
//! Regeneration (deliberate, in the PR that changes the surface):
//!
//! ```sh
//! UPDATE_BASELINE=1 cargo test -p nask-mcp --test surface_eval
//! ```
//!
//! Update mode rewrites `baseline/{registry.json,metrics.json}` and emits
//! `baseline/findings.md` (also printed to stdout) — a findings digest
//! formatted for direct `nd comments add`. A regenerated tree must still
//! pass all three gates; run it twice for the determinism proof.
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]
#![expect(
    clippy::cast_precision_loss,
    reason = "counts are small (23 tools, 44 cases); usize/u64 -> f64 widening is exact here"
)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use nask_core::comment;
use nask_core::parse::Document;
use nask_core::vault::Vault;
use nask_mcp::NaskServer;
use rmcp::model::Tool;
use serde::Deserialize;

/// Data directory, relative to the crate manifest.
const SURFACE_EVAL_DIR: &str = "tests/surface_eval";
/// Committed eval manifest (44 cases: 32 core + 12 probe).
const MANIFEST_FILE: &str = "manifest.toml";
/// Old-name -> {tool, op} routes; EMPTY at baseline, extended by fold PRs.
const OP_MAP_FILE: &str = "op_map.toml";
/// Committed stopword list for the description TF-IDF.
const STOPWORDS_FILE: &str = "stopwords.txt";
/// Committed deterministic fixture vault copied into a temp dir per run.
const FIXTURES_SUBDIR: &str = "fixtures/vault";
/// Golden directory.
const BASELINE_SUBDIR: &str = "baseline";
/// Deliberate-regeneration environment variable (house convention).
const REGEN_ENV: &str = "UPDATE_BASELINE";

/// Closed verb lexicon for manifest cases.
const VERB_LEXICON: &[&str] = &[
    "add", "append", "set", "get", "remove", "edit", "update", "insert", "replace", "delete",
    "move", "list", "read", "search", "query", "create", "rename", "import", "validate", "check",
    // The archive hydrate operator verb.
    "hydrate",
];

/// Valid case classes.
const CLASSES: &[&str] = &["core", "probe"];

/// Ratified flag thresholds: flag iff dsim >= `DSIM_FLAG` and nsim >= `NSIM_FLAG`.
const DSIM_FLAG: f64 = 0.25;
const NSIM_FLAG: f64 = 0.5;

/// Absolute tolerance for float comparisons against goldens (same-tree,
/// pinned-toolchain arithmetic; catches any real drift, ignores noise).
const FLOAT_EPS: f64 = 1e-9;

/// Corpus-measured advisory expectations. These are
/// FINDINGS INPUTS recorded beside measured values — never auto-triggers.
const CORPUS_BILL_BYTES: f64 = 161_547.0;
const CORPUS_P_FLAG_PRE_APPROX: f64 = 53.0;
/// FINAL band: floor = the final measured bill, cap = the agreed ceiling.
/// The earlier corpus-ratio calibration (0.80/0.90 of the pre-fold
/// reference: 129,238-145,393 B) bracketed a larger surface; the
/// outputSchema drop plus the description diet brought the bill below the
/// old floor, so the band tracks the final state. The bill clears the
/// ceiling with 73,558 B of headroom. Any further movement is a deliberate
/// surface change to regenerate and record deliberately.
const FINAL_BILL_FLOOR_BYTES: f64 = 71_835.0;
const OWNER_CEILING_BYTES: f64 = 145_393.0;
/// Corpus prediction: tool-level flagged pairs drop 53 -> ~11 (-79%).
const CORPUS_P_FLAG_POST_MAX: f64 = 11.0;

/// Signals whose MEASURED drift is REPORT-ONLY: bill
/// movement is a legitimate deliberate-fold landing, surfaced finding-style
/// by [`registry_bill_matches_baseline`] — never a hard failure in
/// [`eval_metrics_match_baseline`]. Their advisory note and bound SHAPE are
/// still asserted there.
const REPORT_ONLY_SIGNALS: &[&str] = &["bill_bytes", "tokens_est_ceiled"];

// ---------------------------------------------------------------------------
// Committed-input loading
// ---------------------------------------------------------------------------

/// One eval case: an authored selection prompt proxy `{verb, object, entity}`
/// over the closed lexicon, with the tool the author expected to win.
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Case {
    /// Stable case id (unique across the manifest).
    id: String,
    /// `core` (must stay UNIQUE-resolved) or `probe` (deliberately
    /// confusable; kept as fold-disambiguation evidence).
    class: String,
    /// One of the eight aggregation families.
    family: String,
    /// Verb from [`VERB_LEXICON`].
    verb: String,
    /// Object noun phrase (tokens subset-match the name; the phrase may
    /// alternatively appear verbatim in the description).
    object: String,
    /// Entity discriminator (`doc`, `issue`, `vault`, ...).
    entity: String,
    /// The tool this case intends to select (live name, or an `op_map.toml`
    /// key post-fold).
    expect_tool: String,
    /// Minimal realistic argument keys; VALUES ground fixture objects,
    /// KEYS feed the params-subset-props score component.
    #[serde(default)]
    params: BTreeMap<String, String>,
}

/// The `[[case]]` manifest.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    case: Vec<Case>,
}

/// Post-fold route for a folded old tool name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpRoute {
    /// Surviving unified tool that owns the operation.
    tool: String,
    /// Operation discriminator inside the unified input schema.
    op: String,
}

/// `op_map.toml`: EMPTY at baseline; fold PRs extend it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpMap {
    #[serde(default)]
    map: BTreeMap<String, OpRoute>,
    /// The optional `[meta]` header declaring the landing stage of a
    /// non-empty map. Baseline (empty map) declares nothing: the
    /// defaults apply.
    #[serde(default)]
    meta: Option<OpMapMeta>,
}

/// `[meta]` table of `op_map.toml`: the landing-stage label and digest
/// title — data in the committed file, not hardcoded harness constants,
/// so a new landing only edits `op_map.toml`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpMapMeta {
    /// The metrics.json `stage` value for this landing.
    stage: String,
    /// The findings-digest title for this landing.
    title: String,
}

/// Load the committed manifest, failing loudly when absent.
fn load_manifest(dir: &Path) -> Manifest {
    let path = dir.join(MANIFEST_FILE);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "manifest {} must exist and be readable: {e}",
            path.display()
        )
    });
    toml::from_str(&text)
        .unwrap_or_else(|e| panic!("manifest {} must parse as TOML: {e}", path.display()))
}

/// Load the op map.
fn load_op_map(dir: &Path) -> OpMap {
    let path = dir.join(OP_MAP_FILE);
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("op map {} must exist and be readable: {e}", path.display()));
    toml::from_str(&text)
        .unwrap_or_else(|e| panic!("op map {} must parse as TOML: {e}", path.display()))
}

/// The metrics.json `stage` value: pre-fold while the op map is empty,
/// otherwise the `[meta].stage` the landing declares in `op_map.toml`
/// (never a hardcoded label). The two inconsistent states are loud,
/// mirroring the loader panics.
#[must_use]
fn stage_label(op_map: &OpMap) -> String {
    match (&op_map.meta, op_map.map.is_empty()) {
        (Some(meta), false) => meta.stage.clone(),
        (Some(meta), true) => panic!(
            "op_map.toml declares [meta] stage {:?} but [map] is empty — \
             a landing-stage label needs fold routes; drop [meta] or add them",
            meta.stage
        ),
        (None, false) => panic!(
            "op_map.toml carries fold routes without [meta]: declare \
             [meta].stage and [meta].title for the landing"
        ),
        (None, true) => "pre_fold_baseline".to_owned(),
    }
}

/// The findings-digest title for the current stage: `[meta].title`
/// when declared, else the pre-fold default.
#[must_use]
fn stage_title(op_map: &OpMap) -> String {
    match (&op_map.meta, op_map.map.is_empty()) {
        (Some(meta), false) => meta.title.clone(),
        (Some(meta), true) => panic!(
            "op_map.toml declares [meta] title {:?} but [map] is empty — \
             a landing-stage title needs fold routes; drop [meta] or add them",
            meta.title
        ),
        (None, false) => panic!(
            "op_map.toml carries fold routes without [meta]: declare \
             [meta].stage and [meta].title for the landing"
        ),
        (None, true) => "PRE-FOLD baseline".to_owned(),
    }
}

/// Load the committed stopword list (lowercased, one word per line).
fn load_stopwords(dir: &Path) -> BTreeSet<String> {
    let path = dir.join(STOPWORDS_FILE);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "stopword list {} must exist and be readable: {e}",
            path.display()
        )
    });
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_ascii_lowercase)
        .collect()
}

// ---------------------------------------------------------------------------
// Registry analysis (bill, tokens, per-tool fields, pairwise components)
// ---------------------------------------------------------------------------

/// Derived per-tool record persisted into `registry.json`.
struct ToolRec {
    name: String,
    props: BTreeSet<String>,
    name_tokens: Vec<String>,
    desc_token_count: usize,
    desc_unique_tokens: usize,
    read_only_hint: Option<bool>,
}

/// One unordered pair's confusability components (i < j by name).
struct PairComp {
    a: String,
    b: String,
    nsim: f64,
    dsim: f64,
    ssim: f64,
}

/// Full registry analysis: everything the metrics and the goldens derive
/// from, computed once per test run from the real registry walk.
struct Analysis {
    tools: Vec<ToolRec>,
    bill_bytes: u64,
    tokens_est_ceiled: u64,
    pairs: Vec<PairComp>,
    p_flag: usize,
    mean_c: f64,
    flagged: BTreeSet<(String, String)>,
}

/// Name tokens: lowercase, underscore-split. Names are curated, so no
/// length/stopword filtering applies.
fn name_tokens(name: &str) -> Vec<String> {
    name.split('_').map(str::to_ascii_lowercase).collect()
}

/// Description words: lowercase, non-alphanumeric split, words of >= 3
/// chars, committed stopwords dropped, ONE trailing-`s` strip (spec order).
fn desc_words(text: &str, stopwords: &BTreeSet<String>) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .filter(|w| !stopwords.contains(*w))
        .map(|w| w.strip_suffix('s').unwrap_or(w).to_owned())
        .collect()
}

/// Input-schema property names of a tool.
fn props_of(tool: &Tool) -> BTreeSet<String> {
    tool.input_schema
        .get("properties")
        .and_then(serde_json::Value::as_object)
        .map_or_default(|properties| properties.keys().cloned().collect())
}

/// Ratio of set intersections over the smaller side (0.0 when emptier is
/// empty) — the shape shared by nsim and ssim.
fn overlap_ratio<T: PartialEq>(a: &[T], b: &[T]) -> f64 {
    let (shorter, longer) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if shorter.is_empty() {
        return 0.0;
    }
    let hits = shorter.iter().filter(|t| longer.contains(t)).count();
    hits as f64 / shorter.len() as f64
}

/// Cosine similarity between two TF-IDF weighted vectors.
fn cosine(a: &BTreeMap<String, f64>, b: &BTreeMap<String, f64>) -> f64 {
    let dot: f64 = a
        .iter()
        .filter_map(|(t, wa)| b.get(t).map(|wb| wa * wb))
        .sum();
    let norm_a = a.values().map(|w| w * w).sum::<f64>().sqrt();
    let norm_b = b.values().map(|w| w * w).sum::<f64>().sqrt();
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a * norm_b)
}

/// Analyze the live registry: byte bill, per-tool derived fields, pairwise
/// nsim/dsim/ssim, and the flag aggregates.
fn analyze(tools: &[Tool], stopwords: &BTreeSet<String>) -> Analysis {
    // Authoritative bill: UTF-8 bytes of the COMPACT serde_json of the full
    // tool-record array, exactly as `tools/list` would frame it.
    let bill_bytes = serde_json::to_vec(&tools)
        .expect("tool array serializes")
        .len() as u64;

    let mut records = Vec::with_capacity(tools.len());
    let mut vectors = BTreeMap::<String, BTreeMap<String, f64>>::new();
    for tool in tools {
        let words = desc_words(tool.description.as_deref().unwrap_or(""), stopwords);
        // TF-IDF weights: raw term frequency times ln(N / df); df is computed
        // over the same corpus below, so a second pass fills the idf factor.
        let mut tf = BTreeMap::<String, f64>::new();
        for w in &words {
            *tf.entry(w.clone()).or_default() += 1.0;
        }
        vectors.insert(tool.name.to_string(), tf);
        records.push(ToolRec {
            name: tool.name.to_string(),
            props: props_of(tool),
            name_tokens: name_tokens(&tool.name),
            desc_token_count: words.len(),
            desc_unique_tokens: {
                let uniq: BTreeSet<&String> = words.iter().collect();
                uniq.len()
            },
            read_only_hint: tool.annotations.as_ref().and_then(|a| a.read_only_hint),
        });
    }
    // Second TF-IDF pass: multiply each term by ln(N / df).
    let n = vectors.len() as f64;
    let mut df = BTreeMap::<String, usize>::new();
    for tf in vectors.values() {
        for term in tf.keys() {
            *df.entry(term.clone()).or_default() += 1;
        }
    }
    for tf in vectors.values_mut() {
        for (term, w) in tf.iter_mut() {
            // df >= 1 by construction: only corpus-seen terms are present.
            let idf = (n / df[term] as f64).ln();
            *w *= idf;
        }
    }

    // Ordered tool records (by name) and the pairwise component matrix.
    records.sort_by(|a, b| a.name.cmp(&b.name));
    let mut pairs = Vec::new();
    for i in 0..records.len() {
        for j in (i + 1)..records.len() {
            let (ri, rj) = (&records[i], &records[j]);
            let nsim = overlap_ratio(&ri.name_tokens, &rj.name_tokens);
            let ssim = overlap_ratio(
                &ri.props.iter().collect::<Vec<_>>(),
                &rj.props.iter().collect::<Vec<_>>(),
            );
            let dsim = cosine(&vectors[&ri.name], &vectors[&rj.name]);
            pairs.push(PairComp {
                a: ri.name.clone(),
                b: rj.name.clone(),
                nsim,
                dsim,
                ssim,
            });
        }
    }

    let flagged: BTreeSet<(String, String)> = pairs
        .iter()
        .filter(|p| p.dsim >= DSIM_FLAG && p.nsim >= NSIM_FLAG)
        .map(|p| (p.a.clone(), p.b.clone()))
        .collect();
    let mean_c = if pairs.is_empty() {
        0.0
    } else {
        pairs
            .iter()
            .map(|p| p.nsim.max(p.dsim).max(p.ssim))
            .sum::<f64>()
            / pairs.len() as f64
    };

    Analysis {
        tokens_est_ceiled: bill_bytes.div_ceil(4),
        bill_bytes,
        tools: records,
        pairs,
        p_flag: flagged.len(),
        mean_c,
        flagged,
    }
}

// ---------------------------------------------------------------------------
// Selection simulation (the corpus spec mechanics)
// ---------------------------------------------------------------------------

/// Simulation outcome for one case.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Exactly one top-scored candidate and it is the expected tool.
    Unique,
    /// Two or more candidates tie at the top score.
    Ambiguous,
    /// No candidate satisfies even the relaxed V^O filter.
    Missing,
    /// A unique winner, but not the tool the author expected.
    Misselect,
}

impl Outcome {
    const fn label(self) -> &'static str {
        match self {
            Self::Unique => "UNIQUE",
            Self::Ambiguous => "AMBIGUOUS",
            Self::Missing => "MISSING",
            Self::Misselect => "MISSELECT",
        }
    }
}

/// Result row for one simulated case.
struct CaseResult {
    case: Case,
    outcome: Outcome,
    /// Top-scored candidate(s): singleton for UNIQUE/MISSELECT.
    winners: Vec<String>,
    /// True when cand0 {V^O^E} was empty and the relaxed cand1 {V^O} was used.
    relaxed: bool,
    /// Candidate count at the working filter level.
    candidates: usize,
}

/// Whole-word membership in a token slice.
fn word_in(tokens: &[String], word: &str) -> bool {
    tokens.iter().any(|t| t == word)
}

/// Object match: object TOKENS all present among name tokens, OR the object
/// phrase appears verbatim in the lowercased description.
fn object_matches(object: &str, tool_name_tokens: &[String], desc_lower: &str) -> bool {
    let tokens: Vec<String> = object
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let subset = !tokens.is_empty() && tokens.iter().all(|t| tool_name_tokens.contains(t));
    subset || desc_lower.contains(&object.to_ascii_lowercase())
}

/// Two-level resolution for a case whose expected tool was folded: the
/// TOOL is resolved mechanically via `op_map`; the OP variant must win
/// uniquely against that tool's extracted discriminators. Score mirrors
/// the tool-level shape (object tokens 2, verb-via-last-token 1,
/// route-affirmation 1); entity matching stays a tool-level concern and
/// is skipped here. Token comparisons apply the SAME one-trailing-`s`
/// strip the tool-level matcher uses: the element discriminators are
/// singular element kinds (`link`) while the manifest speaks plural
/// nouns (`links`) — without the shared normalization the routed probe
/// cannot resolve at all.
fn simulate_routed(
    case: &Case,
    route: &OpRoute,
    op_tags: &BTreeMap<String, Vec<String>>,
) -> CaseResult {
    let miss = |outcome| CaseResult {
        case: case.clone(),
        outcome,
        winners: Vec::new(),
        relaxed: false,
        candidates: 0,
    };
    // One trailing-`s` strip (the desc_words convention) for tag and
    // case tokens alike, lowercase throughout.
    let norm =
        |word: &str| -> String { word.strip_suffix('s').unwrap_or(word).to_ascii_lowercase() };
    let Some(tags) = op_tags.get(&route.tool) else {
        return miss(Outcome::Missing);
    };
    if !tags.iter().any(|tag| tag == &route.op) {
        return miss(Outcome::Misselect);
    }
    let object_tokens: Vec<String> = case
        .object
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(&norm)
        .collect();
    let case_verb = norm(&case.verb);
    let scored: Vec<(usize, String)> = tags
        .iter()
        .filter(|tag| {
            let token_parts: Vec<String> = tag.split('_').map(&norm).collect();
            let verb_ok = token_parts.last().is_some_and(|last| *last == case_verb)
                || word_in(&token_parts, &case_verb);
            let object_ok =
                !object_tokens.is_empty() && object_tokens.iter().all(|t| token_parts.contains(t));
            verb_ok || object_ok
        })
        .map(|tag| {
            let token_parts: Vec<String> = tag.split('_').map(&norm).collect();
            let obj = usize::from(
                !object_tokens.is_empty() && object_tokens.iter().all(|t| token_parts.contains(t)),
            );
            let verb = usize::from(token_parts.last().is_some_and(|last| *last == case_verb));
            let affirm = usize::from(tag == &route.op);
            (obj * 2 + verb + affirm, (*tag).clone())
        })
        .collect();
    if scored.is_empty() {
        return miss(Outcome::Missing);
    }
    let mut sorted = scored;
    sorted.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let top = sorted[0].0;
    let winners = sorted
        .iter()
        .filter(|(score, _)| *score == top)
        .map(|(_, tag)| format!("{}/{}", route.tool, tag))
        .collect::<Vec<_>>();
    let outcome = if winners.len() > 1 {
        Outcome::Ambiguous
    } else if winners[0] == format!("{}/{}", route.tool, route.op) {
        Outcome::Unique
    } else {
        Outcome::Misselect
    };
    CaseResult {
        case: case.clone(),
        outcome,
        winners,
        relaxed: false,
        candidates: tags.len(),
    }
}

/// Simulate every manifest case against the live registry.
#[expect(
    clippy::too_many_lines,
    reason = "mirrors the ratified corpus mechanics section-by-section; splitting hides the mapping"
)]
fn simulate(
    manifest: &Manifest,
    tools: &[Tool],
    stopwords: &BTreeSet<String>,
    op_map: &OpMap,
) -> Vec<CaseResult> {
    // Cheap per-tool predicate inputs, precomputed once.
    let prepped: Vec<(String, Vec<String>, Vec<String>, String)> = tools
        .iter()
        .map(|tool| {
            let tokens = name_tokens(&tool.name);
            let desc = tool.description.as_deref().unwrap_or("");
            (
                tool.name.to_string(),
                tokens,
                desc_words(desc, stopwords),
                desc.to_ascii_lowercase(),
            )
        })
        .collect();

    // Precompute the folded op tags per tool for routed (post-fold)
    // case resolution.
    let op_tags: BTreeMap<String, Vec<String>> = tools
        .iter()
        .map(|tool| (tool.name.to_string(), op_discriminators(tool)))
        .collect();

    manifest
        .case
        .iter()
        .map(|case| {
            if let Some(route) = op_map.map.get(&case.expect_tool) {
                return simulate_routed(case, route, &op_tags);
            }
            let verb_ok = |tokens: &[String], words: &[String]| {
                tokens.last().is_some_and(|last| last == &case.verb) || word_in(words, &case.verb)
            };
            let entity_ok = |tokens: &[String], words: &[String]| {
                word_in(tokens, &case.entity) || word_in(words, &case.entity)
            };

            // cand0 {V ^ O ^ E}, relaxing to cand1 {V ^ O} when empty.
            let strict: Vec<&(String, Vec<String>, Vec<String>, String)> = prepped
                .iter()
                .filter(|(_, tokens, words, desc)| {
                    verb_ok(tokens, words)
                        && object_matches(&case.object, tokens, desc)
                        && entity_ok(tokens, words)
                })
                .collect();
            let (working, relaxed) = if strict.is_empty() {
                (
                    prepped
                        .iter()
                        .filter(|(_, tokens, words, desc)| {
                            verb_ok(tokens, words) && object_matches(&case.object, tokens, desc)
                        })
                        .collect::<Vec<_>>(),
                    true,
                )
            } else {
                (strict, false)
            };

            if working.is_empty() {
                return CaseResult {
                    case: case.clone(),
                    outcome: Outcome::Missing,
                    winners: Vec::new(),
                    relaxed,
                    candidates: 0,
                };
            }

            // score = 2*[object tokens in name] + 1*[V via name] + 1*[params subset props]
            let props_by_name: BTreeMap<String, BTreeSet<String>> = tools
                .iter()
                .map(|tool| (tool.name.to_string(), props_of(tool)))
                .collect();
            let score = |name: &str, tokens: &[String]| -> usize {
                let object_tokens: Vec<String> = case
                    .object
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .filter(|t| !t.is_empty())
                    .map(str::to_ascii_lowercase)
                    .collect();
                let obj_in_name =
                    !object_tokens.is_empty() && object_tokens.iter().all(|t| tokens.contains(t));
                let verb_via_name = tokens.last().is_some_and(|last| last == &case.verb);
                let params_subset = case
                    .params
                    .keys()
                    .all(|k| props_by_name.get(name).is_some_and(|p| p.contains(k)));
                usize::from(obj_in_name) * 2
                    + usize::from(verb_via_name)
                    + usize::from(params_subset)
            };
            let mut scored: Vec<(usize, &str)> = working
                .iter()
                .map(|(name, tokens, _, _)| (score(name, tokens), name.as_str()))
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
            let top = scored[0].0;
            let mut winners: Vec<String> = scored
                .iter()
                .filter(|(s, _)| *s == top)
                .map(|(_, n)| (*n).to_owned())
                .collect();
            winners.sort();

            let outcome = if winners.len() > 1 {
                Outcome::Ambiguous
            } else if winners[0] == case.expect_tool {
                Outcome::Unique
            } else {
                Outcome::Misselect
            };
            CaseResult {
                case: case.clone(),
                outcome,
                winners,
                relaxed,
                candidates: working.len(),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Aggregates
// ---------------------------------------------------------------------------

/// Overall + per-family aggregate rates.
struct Aggregates {
    sdr_core: f64,
    ar_all: f64,
    mgr_all: f64,
    misselected: usize,
    /// family -> (core cases, core UNIQUE, all cases)
    families: BTreeMap<String, (usize, usize, usize)>,
}

fn aggregates(results: &[CaseResult]) -> Aggregates {
    let core: Vec<&CaseResult> = results.iter().filter(|r| r.case.class == "core").collect();
    let sdr_core = if core.is_empty() {
        0.0
    } else {
        core.iter().filter(|r| r.outcome == Outcome::Unique).count() as f64 / core.len() as f64
    };
    let ambiguous = results
        .iter()
        .filter(|r| r.outcome == Outcome::Ambiguous)
        .count();
    let missing = results
        .iter()
        .filter(|r| r.outcome == Outcome::Missing)
        .count();
    let mut families = BTreeMap::new();
    for r in results {
        let e = families.entry(r.case.family.clone()).or_insert((0, 0, 0));
        e.2 += 1;
        if r.case.class == "core" {
            e.0 += 1;
            if r.outcome == Outcome::Unique {
                e.1 += 1;
            }
        }
    }
    Aggregates {
        sdr_core,
        ar_all: ambiguous as f64 / results.len() as f64,
        mgr_all: missing as f64 / results.len() as f64,
        misselected: results
            .iter()
            .filter(|r| r.outcome == Outcome::Misselect)
            .count(),
        families,
    }
}

// ---------------------------------------------------------------------------
// Golden serialization (typed enough to be diff-stable, loose enough to diff)
// ---------------------------------------------------------------------------

/// Build `baseline/registry.json` as a diff-stable Value (sorted keys via
/// BTreeMap-backed maps, fixed field order, trailing newline added by writer).
fn registry_value(analysis: &Analysis) -> serde_json::Value {
    let tools: Vec<serde_json::Value> = analysis
        .tools
        .iter()
        .map(|t| {
            serde_json::json!({
                "name": t.name,
                "props": t.props.iter().collect::<Vec<_>>(),
                "name_tokens": t.name_tokens,
                "desc_token_count": t.desc_token_count,
                "desc_unique_tokens": t.desc_unique_tokens,
                "read_only_hint": t.read_only_hint,
            })
        })
        .collect();
    let pairs: Vec<serde_json::Value> = analysis
        .pairs
        .iter()
        .map(|p| serde_json::json!([p.a, p.b, p.nsim, p.dsim, p.ssim]))
        .collect();
    serde_json::json!({
        "captured_from": "NaskServer::tool_router().list_all()",
        "confusability_rule": "flag pair iff dsim >= 0.25 AND nsim >= 0.5 (conjunction); ssim persisted but NOT flagging",
        "tokenizer_note": "descriptions: lowercase, non-alnum split, >=3 chars, committed stopwords.txt, one trailing-s strip; names: underscore tokens",
        "tfidf_note": "cosine over tf*ln(N/df)",
        "bill_note": "UTF-8 bytes of compact serde_json of the full tool-record array (authoritative); tokens_est = ceil(bytes/4) labeled approximation",
        "tool_count": analysis.tools.len(),
        "bill_bytes": analysis.bill_bytes,
        "tokens_est_ceiled": analysis.tokens_est_ceiled,
        "tools": tools,
        "pairs": pairs,
    })
}

/// One advisory-signal slot: measured value + expected-range fields recorded
/// BESIDE it (the advisory expectations; findings inputs).
struct Signal {
    measured: f64,
    expected_min: Option<f64>,
    expected_max: Option<f64>,
    expected_note: String,
}

impl Signal {
    fn to_value(&self) -> serde_json::Value {
        serde_json::json!({
            "measured": self.measured,
            "expected_min": self.expected_min,
            "expected_max": self.expected_max,
            "expected_note": self.expected_note,
        })
    }
}

/// Build `baseline/metrics.json`.
#[expect(
    clippy::too_many_lines,
    reason = "the golden's full schema (signals, cases, families, flagged pairs) in one diff-stable builder"
)]
fn metrics_value(
    analysis: &Analysis,
    results: &[CaseResult],
    aggs: &Aggregates,
    stage_label: &str,
) -> serde_json::Value {
    let signals = serde_json::json!({
        "bill_bytes": Signal {
            measured: analysis.bill_bytes as f64,
            expected_min: Some(FINAL_BILL_FLOOR_BYTES),
            expected_max: Some(OWNER_CEILING_BYTES),
            expected_note: format!(
                "final band {FINAL_BILL_FLOOR_BYTES:.0}-{OWNER_CEILING_BYTES:.0} B: \
                 floor = the final measured bill, cap = the agreed ceiling. The \
                 corpus-ratio band (129,238-145,393 B of the {CORPUS_BILL_BYTES:.0} B \
                 pre-fold reference) bracketed a larger surface; the outputSchema drop \
                 + the description diet brought the bill below the old floor. Final \
                 headroom 73,558 B."
            ),
        }
        .to_value(),
        "tokens_est_ceiled": Signal {
            measured: analysis.tokens_est_ceiled as f64,
            expected_min: None,
            expected_max: None,
            expected_note: "labeled approximation ceil(bytes/4); bytes authoritative".to_owned(),
        }
        .to_value(),
        "sdr_core": Signal {
            measured: aggs.sdr_core,
            expected_min: Some(1.0),
            expected_max: None,
            expected_note: "no core case loses UNIQUE resolution post-fold; per-case diff finding otherwise".to_owned(),
        }
        .to_value(),
        "ar_all": Signal {
            measured: aggs.ar_all,
            expected_min: None,
            expected_max: Some(0.10),
            expected_note: "ambiguous rate trending down across stages; program aim <= 0.10".to_owned(),
        }
        .to_value(),
        "mgr_all": Signal {
            measured: aggs.mgr_all,
            expected_min: None,
            expected_max: Some(0.0),
            expected_note: "missing selections should vanish as folds land; probes may legitimately sit at MISS".to_owned(),
        }
        .to_value(),
        "misselected_total": Signal {
            measured: aggs.misselected as f64,
            expected_min: None,
            expected_max: Some(0.0),
            expected_note: "unique winner != expected tool; investigate before folding".to_owned(),
        }
        .to_value(),
        "p_flag_pairs": Signal {
            measured: analysis.p_flag as f64,
            expected_min: None,
            expected_max: Some(CORPUS_P_FLAG_POST_MAX),
            expected_note: format!(
                "conjunction rule (dsim>=0.25 AND nsim>=0.5); corpus sweep pre-fold \
                 approx {CORPUS_P_FLAG_PRE_APPROX:.0}, predicted post-fold approx \
                 {CORPUS_P_FLAG_POST_MAX:.0}"
            ),
        }
        .to_value(),
        "mean_c": Signal {
            measured: aggs_mean_c(analysis),
            expected_min: None,
            expected_max: None,
            expected_note: "mean of max(nsim, dsim, ssim) over all unordered pairs; non-increasing across stages, \
                 with one recorded structural-floor exception: the uniform per-call `full_payload` property \
                 text is identical on every tool schema and raises pair-similarity by construction — its \
                 contribution is a floor, not a fold regression".to_owned(),
        }
        .to_value(),
    });

    let cases: Vec<serde_json::Value> = results
        .iter()
        .map(|r| {
            serde_json::json!({
                "id": r.case.id,
                "class": r.case.class,
                "family": r.case.family,
                "outcome": r.outcome.label(),
                "winners": r.winners,
                "expect_tool": r.case.expect_tool,
                "relaxed": r.relaxed,
                "candidates": r.candidates,
            })
        })
        .collect();
    let families: serde_json::Map<String, serde_json::Value> = aggs
        .families
        .iter()
        .map(|(family, (core_n, unique_n, all_n))| {
            let sdr = if *core_n == 0 {
                0.0
            } else {
                *unique_n as f64 / *core_n as f64
            };
            (
                family.clone(),
                serde_json::json!({"core": core_n, "core_unique": unique_n, "all": all_n, "sdr": sdr}),
            )
        })
        .collect();
    let flagged: Vec<serde_json::Value> = analysis
        .pairs
        .iter()
        .filter(|p| analysis.flagged.contains(&(p.a.clone(), p.b.clone())))
        .map(|p| {
            serde_json::json!({
                "a": p.a, "b": p.b, "nsim": p.nsim, "dsim": p.dsim, "ssim": p.ssim,
            })
        })
        .collect();

    serde_json::json!({
        "stage": stage_label,
        "signals": signals,
        "cases": cases,
        "families": families,
        "flagged_pairs": flagged,
    })
}

/// meanC lives on the analysis; small adapter for the metrics builder.
const fn aggs_mean_c(analysis: &Analysis) -> f64 {
    analysis.mean_c
}

/// Canonical golden text: key-sorted, pretty-printed, trailing newline.
fn canonical_pretty(value: &serde_json::Value) -> String {
    // Keys are inserted in sorted construction order throughout this file;
    // pretty-print + newline mirrors the surface_snapshots convention.
    let mut text = serde_json::to_string_pretty(value).expect("value serializes");
    text.push('\n');
    text
}

// ---------------------------------------------------------------------------
// Findings digest (formatted for direct `nd comments add`)
// ---------------------------------------------------------------------------

/// Build the human-readable findings digest beside metrics.json: measured-vs-
/// expected per signal, top confusable pairs, bill delta, selection rates.
///
/// Emitted markdown must be rumdl-clean AT THE SOURCE (leading h1, blank
/// lines around every list) so the committed golden passes the pre-commit
/// markdown lint without hook-side excludes.
#[expect(
    clippy::format_push_string,
    reason = "the digest IS display-text assembly; appending formatted lines to a String is the point"
)]
fn findings_digest(
    stage_label: &str,
    prefold_bill: Option<u64>,
    analysis: &Analysis,
    results: &[CaseResult],
    aggs: &Aggregates,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# Surface-eval {stage_label} — findings digest\n\n"
    ));
    out.push_str("Advisory signals (measured vs expected; deviations are findings to investigate, never triggers):\n\n");
    out.push_str("| signal | measured | expected (advisory) |\n| --- | --- | --- |\n");
    // Primary delta base: the committed pre-fold baseline bytes (the
    // registry.json golden's bill_bytes), integer-exact end
    // to end; the corpus prediction stays a secondary labeled value.
    let band = format!(
        "final band {FINAL_BILL_FLOOR_BYTES:.0}-{OWNER_CEILING_BYTES:.0} B \
         (re-set over the corpus-ratio band)",
    );
    match prefold_bill {
        Some(baseline) => {
            let delta = analysis.bill_bytes.cast_signed() - baseline.cast_signed();
            let delta_pct = delta as f64 / baseline as f64 * 100.0;
            out.push_str(&format!(
                "| bill_bytes | {} B | Δ {delta:+} B ({delta_pct:+.2}%) vs pre-fold \
                 baseline {baseline} B; corpus ref {CORPUS_BILL_BYTES:.0} B (secondary); \
                 {band} |\n",
                analysis.bill_bytes,
            ));
        }
        None => out.push_str(&format!(
            "| bill_bytes | {} B | no committed registry golden readable — corpus ref \
             {CORPUS_BILL_BYTES:.0} B only; {band} |\n",
            analysis.bill_bytes,
        )),
    }
    out.push_str(&format!(
        "| tokens_est | ~{} (chars/4 approx) | advisory ±20%; bytes authoritative |\n",
        analysis.tokens_est_ceiled,
    ));
    out.push_str(&format!(
        "| SDR_core | {:.3} | 1.000 floor — no core case loses UNIQUE |\n",
        aggs.sdr_core
    ));
    out.push_str(&format!(
        "| AR_all | {:.3} | program aim ≤ 0.100, non-increasing |\n",
        aggs.ar_all
    ));
    out.push_str(&format!(
        "| MGR_all | {:.3} | ↓ toward 0.0 as folds land |\n",
        aggs.mgr_all
    ));
    out.push_str(&format!(
        "| misselects | {} | 0 — unique-winner-must-be-expect |\n",
        aggs.misselected
    ));
    out.push_str(&format!(
        "| P_flag | {} | corpus pre ≈ {}, predicted post ≈ {} |\n",
        analysis.p_flag, CORPUS_P_FLAG_PRE_APPROX, CORPUS_P_FLAG_POST_MAX
    ));
    out.push_str(&format!(
        "| meanC | {:.4} | non-increasing across stages, except the recorded structural floor: \
         the uniform `full_payload` property is identical on every schema |\n\n",
        analysis.mean_c
    ));

    let mut flagged: Vec<&PairComp> = analysis
        .pairs
        .iter()
        .filter(|p| analysis.flagged.contains(&(p.a.clone(), p.b.clone())))
        .collect();
    flagged.sort_by(|a, b| b.dsim.total_cmp(&a.dsim));
    out.push_str(&format!(
        "Top confusable pairs (dsim ≥ 0.25 ∧ nsim ≥ 0.5; showing up to 10 of {}):\n\n",
        flagged.len()
    ));
    for p in flagged.iter().take(10) {
        out.push_str(&format!(
            "- {} ↔ {} — dsim {:.3}, nsim {:.3}, ssim {:.3}\n",
            p.a, p.b, p.dsim, p.nsim, p.ssim
        ));
    }
    out.push_str("\nPer-family SDR (core UNIQUE / core):\n\n");
    for (family, (core_n, unique_n, all_n)) in &aggs.families {
        let sdr = if *core_n == 0 {
            0.0
        } else {
            *unique_n as f64 / *core_n as f64
        };
        out.push_str(&format!(
            "- {family}: {unique_n}/{core_n} = {sdr:.3} ({all_n} cases incl. probes)\n"
        ));
    }
    let non_resolved: Vec<String> = results
        .iter()
        .filter(|r| r.case.class == "probe")
        .map(|r| format!("{} [{}]", r.case.id, r.outcome.label()))
        .collect();
    out.push_str(&format!(
        "\nProbe states kept as fold evidence: {}\n",
        non_resolved.join(", ")
    ));
    out.push_str("\nPaste-ready: attach `baseline/findings.md` to the change note.\n");
    out
}

// ---------------------------------------------------------------------------
// Op-level extraction (discriminator convention)
// ---------------------------------------------------------------------------

/// Collect every route discriminator under a tool's input schema: the
/// typed element-op tags (`properties.op.const` inside the serialized
/// oneOf members) PLUS the flat enum values of the routed views:
/// `properties.scope.enum` on the flat `search` schema,
/// `properties.view` on the flat `elements` schema,
/// `properties.view` on the flat `read` schema, and
/// `properties.kind` on the flat `list` schema; resolution across
/// (tool, discriminator) must be UNIQUE.
#[must_use]
fn op_discriminators(tool: &Tool) -> Vec<String> {
    let root = serde_json::to_value(&tool.input_schema).expect("input schema serializes");
    let mut value = root.clone();
    resolve_schema_refs(&mut value, &root);
    let mut tags = Vec::new();
    collect_op_consts(&value, &mut tags);
    collect_flat_enums(&value, &mut tags);
    tags.sort();
    tags.dedup();
    tags
}

/// Inline every `{"$ref": "#/..."}` in place (the schemars output keeps
/// the union in `$defs`; the extractor walks concrete members).
fn resolve_schema_refs(value: &mut serde_json::Value, root: &serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(pointer) = map.get("$ref").and_then(serde_json::Value::as_str) {
                if let Some(target) = lookup_json_pointer(root, pointer) {
                    *value = target;
                    resolve_schema_refs(value, root);
                }
                return;
            }
            for child in map.values_mut() {
                resolve_schema_refs(child, root);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items.iter_mut() {
                resolve_schema_refs(item, root);
            }
        }
        _ => {}
    }
}

/// JSON-pointer lookup for local (#/...) references (~0/~1 escapes
/// decoded; nask's generated names need none of them).
fn lookup_json_pointer(root: &serde_json::Value, pointer: &str) -> Option<serde_json::Value> {
    let trimmed = pointer.strip_prefix('#').unwrap_or(pointer);
    if trimmed.is_empty() {
        return Some(root.clone());
    }
    let mut node = root;
    for raw_segment in trimmed.split('/').filter(|segment| !segment.is_empty()) {
        let segment = raw_segment.replace("~1", "/").replace("~0", "~");
        node = node.get(&segment)?;
    }
    Some(node.clone())
}

/// Recursive walk collecting sibling const strings under property key
/// named exactly `op`.
fn collect_op_consts(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(const_tag) = map
                .get("op")
                .and_then(|op| op.get("const"))
                .and_then(serde_json::Value::as_str)
            {
                out.push(const_tag.to_string());
            }
            for child in map.values() {
                collect_op_consts(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_op_consts(item, out);
            }
        }
        _ => {}
    }
}

/// Recursive walk collecting the string values of flat enum properties
/// named exactly `scope`, `element`, `view`, `kind`, or `op` (the
/// routed-view discriminators; same convention: the discriminator is an
/// enum property, not a oneOf member `op`, so the harness must extract it
/// mechanically or routed resolution cannot happen). schemars 1
/// serializes the unit enum behind a `$ref` to a `$defs` entry whose
/// members are `{"const": "<value>"}` records, so after
/// `resolve_schema_refs` inlines the ref the values are the const
/// strings under the property.
fn collect_flat_enums(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for key in ["scope", "element", "view", "kind", "op"] {
                if let Some(prop) = map.get(key) {
                    collect_const_strings(prop, out);
                }
            }
            for child in map.values() {
                collect_flat_enums(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_flat_enums(item, out);
            }
        }
        _ => {}
    }
}

/// Collect every `const` string inside a (ref-resolved) schema subtree.
fn collect_const_strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(const_tag) = map.get("const").and_then(serde_json::Value::as_str) {
                out.push(const_tag.to_string());
            }
            for child in map.values() {
                collect_const_strings(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_const_strings(item, out);
            }
        }
        _ => {}
    }
}

/// The flat enum discriminator values (`scope`, `element`, `view`)
/// declared by a tool's input schema.
#[must_use]
fn scope_values(tool: &Tool) -> Vec<String> {
    let root = serde_json::to_value(&tool.input_schema).expect("input schema serializes");
    let mut value = root.clone();
    resolve_schema_refs(&mut value, &root);
    let mut tags = Vec::new();
    collect_flat_enums(&value, &mut tags);
    tags.sort();
    tags.dedup();
    tags
}

/// The property names declared by ONE oneOf member of the tool's input
/// schema (identified by its `op` const tag); used to validate that a
/// manifest case's minimal params fit the folded wire shape.
#[must_use]
fn variant_properties(tool: &Tool, tag: &str) -> Option<Vec<String>> {
    let root = serde_json::to_value(&tool.input_schema).expect("input schema serializes");
    let mut value = root.clone();
    resolve_schema_refs(&mut value, &root);
    find_variant(&value, tag)
}

fn find_variant(value: &serde_json::Value, tag: &str) -> Option<Vec<String>> {
    let serde_json::Value::Object(map) = value else {
        return None;
    };
    // The variant member carries its const discriminator inside its own
    // flattened `properties.op` block.
    let member_tag = map
        .get("properties")
        .and_then(|props| props.get("op"))
        .and_then(|op| op.get("const"))
        .and_then(serde_json::Value::as_str);
    if member_tag == Some(tag) {
        return map
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .map(|properties| properties.keys().cloned().collect());
    }
    for child in map.values() {
        match child {
            serde_json::Value::Array(items) => {
                for item in items {
                    if let Some(found) = find_variant(item, tag) {
                        return Some(found);
                    }
                }
            }
            other => {
                if let Some(found) = find_variant(other, tag) {
                    return Some(found);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Shared plumbing
// ---------------------------------------------------------------------------

/// Crate-relative `surface_eval` data dir.
fn eval_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SURFACE_EVAL_DIR)
}

fn baseline_dir() -> PathBuf {
    eval_dir().join(BASELINE_SUBDIR)
}

/// The committed pre-fold baseline's byte bill — the delta base for the
/// findings digest. Pinned to the GIT-COMMITTED golden via
/// `git show HEAD:` so the reference is immutable across stages AND
/// across repeated `{REGEN_ENV}=1` runs (a plain disk read would race
/// test 2's own overwrite and silently re-base on current bytes).
/// Falls back to the on-disk golden, then to None when neither is
/// readable (fresh harness, non-git checkout).
fn baseline_registry_bill() -> Option<u64> {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let parse_bill = |text: &str| -> Option<u64> {
        serde_json::from_str::<serde_json::Value>(text)
            .ok()?
            .get("bill_bytes")?
            .as_u64()
    };
    if let Ok(out) = std::process::Command::new("git")
        .args(["show", "HEAD:./tests/surface_eval/baseline/registry.json"])
        .current_dir(manifest_dir)
        .output()
        && out.status.success()
    {
        return parse_bill(&String::from_utf8_lossy(&out.stdout));
    }
    fs::read_to_string(baseline_dir().join("registry.json"))
        .ok()
        .and_then(|text| parse_bill(&text))
}

fn update_requested() -> bool {
    std::env::var(REGEN_ENV).is_ok_and(|v| v == "1")
}

/// Write a golden atomically-enough for tests: create dir, write text.
fn write_golden(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("golden has a parent")).expect("create baseline dir");
    fs::write(path, text).expect("write golden");
}

/// Recursively copy the committed fixture vault into a fresh temp vault
/// (house `temp_vault()` pattern; NO RNG — fixture bytes are the seed).
fn temp_fixture_vault() -> PathBuf {
    temp_fixture_vault_named("eval")
}

/// Named variant: distinct call sites (the tool registry walk and the
/// resources census) must not race on one temp dir when tests run in
/// parallel.
fn temp_fixture_vault_named(name: &str) -> PathBuf {
    let src = eval_dir().join(FIXTURES_SUBDIR);
    let dir = nask_core::test_support::scratch_path(format!(
        "nask-mcp-surface-eval-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    Vault::init(&dir, "TEST").expect("vault init");
    copy_dir(&src, &dir);
    dir
}

/// Recursive directory copy used by [`temp_fixture_vault`].
fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create destination dir");
    for entry in fs::read_dir(src)
        .expect("read source dir")
        .filter_map(Result::ok)
    {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir(&from, &to);
        } else {
            fs::copy(&from, &to).expect("copy fixture file");
        }
    }
}

/// Collect the `id:` frontmatter values of all fixture markdown files.
fn fixture_ids(vault_root: &Path) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let stack = vec![vault_root.to_path_buf()];
    let mut dirs = stack;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir)
            .expect("walk vault")
            .filter_map(Result::ok)
        {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                let text = fs::read_to_string(&path).unwrap_or_default();
                let fm = text
                    .strip_prefix("---\n")
                    .map(|rest| rest.split("\n---").next().unwrap_or_default());
                for line in fm.unwrap_or_default().lines() {
                    if let Some(id) = line.strip_prefix("id:") {
                        ids.insert(id.trim().trim_matches('\'').to_owned());
                    }
                }
            }
        }
    }
    ids
}

/// The REAL registry walk — same capture source as `surface_snapshots.rs`.
fn live_tools() -> Vec<Tool> {
    let tools = NaskServer::tool_router().list_all();
    assert!(
        !tools.is_empty(),
        "registry walk returned no tools — capture source is broken"
    );
    tools
}

// ---------------------------------------------------------------------------
// Resources-surface census
// ---------------------------------------------------------------------------

/// A census of the `nask://` resources surface: the listing entries
/// (uri/name/description), the compact listing-projection byte size, and
/// each entry's served bytes (liveness + size). The listing comes from
/// the SAME assembly the server serves (`nask_mcp::resource_listing`),
/// and served bytes come from the single-source read dispatch
/// (`nask_core::resources::read_resource_uri`) — the census can never
/// measure a shadow surface.
///
/// Served reads that fail panic: a listed-but-unreadable URI is a broken
/// surface, and the census must not paper over it.
fn resources_census_value() -> serde_json::Value {
    let root = temp_fixture_vault_named("resources-census");
    let vault = Vault::init(&root, "TEST").expect("fixture vault");
    let listing = nask_mcp::resource_listing(&vault).expect("listing assembly");
    let mut projection = Vec::with_capacity(listing.len());
    let mut entries = Vec::with_capacity(listing.len());
    let mut served_total: usize = 0;
    for resource in &listing {
        let description = resource.description.clone().unwrap_or_default();
        let (text, _) = nask_core::resources::read_resource_uri(&vault, &resource.uri)
            .unwrap_or_else(|error| panic!("resource {} must be readable: {error}", resource.uri));
        served_total += text.len();
        projection.push(serde_json::json!({
            "uri": resource.uri,
            "name": resource.name,
            "description_bytes": description.len(),
        }));
        entries.push(serde_json::json!({
            "uri": resource.uri,
            "name": resource.name,
            "description_bytes": description.len(),
            "served_bytes": text.len(),
        }));
    }
    let listing_bytes = serde_json::to_vec(&projection)
        .expect("listing projection serializes")
        .len();
    // The split is derived from the listing itself: an entry under the
    // template prefix is a template resource, everything else (the
    // effective schema plus every page-registry row) is a static bundled
    // resource. Deriving it keeps the census honest when the page set
    // grows — a hardcoded floor would silently misfile new pages.
    let template_count = listing
        .iter()
        .filter(|resource| resource.uri.starts_with("nask://template/"))
        .count();
    let static_count = listing.len() - template_count;
    serde_json::json!({
        "captured_from": "nask_mcp::resource_listing(&vault) + nask_core::resources::read_resource_uri",
        "listing_note": "listing_bytes = UTF-8 bytes of the compact [{uri, name, description_bytes}] projection (the wire listing carries the same entries plus caching hints); served_bytes per entry is the read dispatch's text length",
        "entry_count": listing.len(),
        "static_count": static_count,
        "template_count": template_count,
        "listing_bytes": listing_bytes,
        "served_total_bytes": served_total,
        "entries": entries,
        "advisory": {
            "listing_bytes_min": (listing_bytes as f64 * 0.8).floor(),
            "listing_bytes_max": (listing_bytes as f64 * 1.2).ceil(),
            "note": "vault-derived resources listing; advisory +/-20% drift band (findings input, never an auto-trigger)",
        },
    })
}

/// Every static bundled resource URI a vault must list: the effective
/// schema plus one entry per page-registry row (the guide, reference,
/// and config pages alike). Derived from the registry, so a new page can
/// never be listed without being asserted here.
fn static_resource_uris() -> Vec<String> {
    let mut uris = vec!["nask://schema".to_string()];
    for page in nask_core::guide::PAGES {
        uris.push(page.uri.to_string());
    }
    uris
}

/// Report (never fail) numeric drift of the live census against a recorded
/// `resources` section — the registry-bill philosophy: a deliberate
/// surface change regenerates with `UPDATE_BASELINE=1` and reviews the
/// diff.
fn resources_drift(
    golden_file: &str,
    recorded: &serde_json::Value,
    live: &serde_json::Value,
) -> Vec<String> {
    let mut drift = Vec::new();
    for field in ["entry_count", "listing_bytes", "served_total_bytes"] {
        let golden = recorded.get(field).and_then(serde_json::Value::as_u64);
        let current = live.get(field).and_then(serde_json::Value::as_u64);
        if golden != current {
            drift.push(format!(
                "{golden_file}: resources.{field} golden {golden:?} -> live {current:?} \
                 (refresh with {REGEN_ENV}=1 and record the delta)"
            ));
        }
    }
    drift
}

// ---------------------------------------------------------------------------
// Test 1 — manifest wellformedness
// ---------------------------------------------------------------------------

/// The eval manifest must be internally consistent and grounded: closed
/// lexicon, clean core/probe partition, resolvable expected tools, params
/// within live properties, and fixture-object references that exist.
#[expect(
    clippy::too_many_lines,
    reason = "one gate per manifest invariant, asserted in reading order; the length is the checklist"
)]
#[test]
fn manifest_is_wellformed() {
    let dir = eval_dir();
    let manifest = load_manifest(&dir);

    assert!(
        !manifest.case.is_empty(),
        "manifest declares no cases — the seed list is missing"
    );
    let mut ids: Vec<&str> = manifest.case.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    let dup_ids: Vec<&str> = ids
        .windows(2)
        .filter(|w| w[0] == w[1])
        .map(|w| w[0])
        .collect();
    assert!(
        dup_ids.is_empty(),
        "duplicate case ids in the manifest: {dup_ids:?}"
    );

    for case in &manifest.case {
        assert!(
            VERB_LEXICON.contains(&case.verb.as_str()),
            "case `{}`: verb `{}` outside the closed lexicon",
            case.id,
            case.verb
        );
        assert!(
            CLASSES.contains(&case.class.as_str()),
            "case `{}`: class `{}` must be one of {CLASSES:?}",
            case.id,
            case.class
        );
        assert!(
            !case.family.is_empty(),
            "case `{}`: family must be declared",
            case.id
        );
        assert!(
            !case.object.is_empty() && !case.entity.is_empty(),
            "case `{}`: object and entity must be declared",
            case.id
        );
    }

    // Partition asserted: both classes present, disjoint, summing to total.
    let core_n = manifest.case.iter().filter(|c| c.class == "core").count();
    let probe_n = manifest.case.iter().filter(|c| c.class == "probe").count();
    assert!(
        core_n > 0 && probe_n > 0 && core_n + probe_n == manifest.case.len(),
        "core/probe partition broken: {core_n} core + {probe_n} probe != {} total",
        manifest.case.len()
    );

    // Every expect.tool resolves live NOW or via op_map.toml (post-fold).
    let tools = live_tools();
    let by_name: BTreeMap<&str, &Tool> = tools
        .iter()
        .map(|tool| (tool.name.as_ref(), tool))
        .collect();
    let op_map = load_op_map(&dir);
    for case in &manifest.case {
        let props = if let Some(tool) = by_name.get(case.expect_tool.as_str()) {
            props_of(tool)
        } else {
            let route = op_map.map.get(&case.expect_tool).unwrap_or_else(|| {
                panic!(
                    "case `{}`: expect_tool `{}` is neither a live tool nor an op_map route",
                    case.id, case.expect_tool
                )
            });
            assert!(
                !route.op.is_empty(),
                "case `{}`: op_map route `{}` must carry a non-empty `op` discriminator",
                case.id,
                case.expect_tool
            );
            let target = by_name.get(route.tool.as_str()).unwrap_or_else(|| {
                panic!(
                    "case `{}`: op_map routes `{}` to unknown tool `{}`",
                    case.id, case.expect_tool, route.tool
                )
            });
            // A route resolves one of two ways: a oneOf const
            // discriminator (the element-op convention) or a flat enum
            // value on a flat schema (the search-scope convention,
            // generalized to `element` and `view`). Anything else is a
            // map typo and fails loudly.
            let const_routed = variant_properties(target, &route.op).is_some();
            let scope_routed = scope_values(target).iter().any(|v| v == &route.op);
            assert!(
                const_routed || scope_routed,
                "case `{}`: routed op `{}` carries neither a const discriminator nor a \
                 scope enum value in `{}`'s schema",
                case.id,
                route.op,
                route.tool
            );
            // Params fit the folded wire shape when they sit in the top-level
            // properties OR the routed variant's own property block.
            let mut union = props_of(target);
            for key in variant_properties(target, &route.op).unwrap_or_default() {
                union.insert(key);
            }
            union
        };
        for key in case.params.keys() {
            assert!(
                props.contains(key),
                "case `{}`: param `{key}` not in the target tool's properties {props:?}",
                case.id
            );
        }
    }

    // Fixture grounding: copy the committed vault, then verify every
    // path-like param value exists and every id-like value is a fixture id.
    let vault = temp_fixture_vault();
    let ids = fixture_ids(&vault);
    assert!(
        ids.len() >= 4,
        "fixture vault must carry at least 4 identifiable objects (docs + issues)"
    );
    for case in &manifest.case {
        for (key, value) in &case.params {
            if value.starts_with("docs/") || value.starts_with("issues/") {
                assert!(
                    vault.join(value).exists(),
                    "case `{}`: param `{key}` references missing fixture object `{value}`",
                    case.id
                );
            }
            if value.len() == 10 && value.starts_with("TEST-") {
                assert!(
                    ids.contains(value),
                    "case `{}`: param `{key}` references unknown fixture id `{value}`",
                    case.id
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Fixture conformance — comment sections parse with the canonical reader
// ---------------------------------------------------------------------------

/// Every committed fixture file's `## Comments` section parses with the
/// canonical comment reader — the durable guard against stale
/// heading-shaped thread bytes. The selection instruments never read
/// fixture comments, so without this gate a stale shape ships silently.
/// At least one fixture must carry a non-empty thread so the guard
/// cannot be satisfied by deleting the comment sections outright.
#[test]
fn fixture_comment_sections_parse() {
    let root = eval_dir().join(FIXTURES_SUBDIR);
    let mut files = Vec::new();
    let mut dirs = vec![root];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir)
            .expect("walk fixture vault")
            .filter_map(Result::ok)
        {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                files.push(path);
            }
        }
    }
    assert!(!files.is_empty(), "fixture vault carries no markdown files");
    files.sort();
    let mut stale = Vec::new();
    let mut threaded_files = 0usize;
    for path in &files {
        let text = fs::read_to_string(path).expect("read fixture file");
        let doc = Document::parse(&text)
            .unwrap_or_else(|error| panic!("{}: fixture does not parse: {error}", path.display()));
        match comment::comments(&doc.body) {
            Ok(comments) => threaded_files += usize::from(!comments.is_empty()),
            Err(error) => stale.push(format!("{}: {error}", path.display())),
        }
    }
    assert!(
        stale.is_empty(),
        "fixture comment sections do not parse with the canonical comment reader:\n{}",
        stale.join("\n")
    );
    assert!(
        threaded_files > 0,
        "no fixture file carries a comment thread (the fixtures must keep one)"
    );
}

// ---------------------------------------------------------------------------
// Test 2 — byte bill vs baseline golden (drift REPORTED, never failed)
// ---------------------------------------------------------------------------

/// The registry bill and derived per-tool/pairwise fields match the
/// `baseline/registry.json` golden. Bill/content drift is REPORTED
/// finding-style (a deliberate fold landing may cause it); only a missing,
/// corrupt, or internally inconsistent golden FAILS.
#[expect(
    clippy::too_many_lines,
    reason = "arrange-gate-report in one readable body; the length is the report structure"
)]
#[test]
fn registry_bill_matches_baseline() {
    let tools = live_tools();
    let stopwords = load_stopwords(&eval_dir());
    let analysis = analyze(&tools, &stopwords);
    let mut live = registry_value(&analysis);
    let golden_path = baseline_dir().join("registry.json");

    if update_requested() {
        // The resources census rides the same golden, so one
        // UPDATE_BASELINE run refreshes the tool registry AND the
        // resources section (single writer — no cross-test file race).
        live["resources"] = resources_census_value();
        write_golden(&golden_path, &canonical_pretty(&live));
        println!(
            "{REGEN_ENV}=1: wrote {} ({} tools, {} B bill, {} resources)",
            golden_path.display(),
            analysis.tools.len(),
            analysis.bill_bytes,
            live["resources"]["entry_count"]
        );
    }

    let golden_text = fs::read_to_string(&golden_path).unwrap_or_else(|e| {
        panic!(
            "baseline golden {} unreadable ({e}) — capture with \
             {REGEN_ENV}=1 cargo test -p nask-mcp --test surface_eval",
            golden_path.display()
        )
    });
    let golden: serde_json::Value =
        serde_json::from_str(&golden_text).expect("baseline registry.json parses as JSON");

    // Structural integrity of the golden (hard failures).
    let g_bill = golden
        .get("bill_bytes")
        .and_then(serde_json::Value::as_u64)
        .expect("golden carries bill_bytes");
    let g_tools = golden
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .expect("golden carries tools array");
    let g_pairs = golden
        .get("pairs")
        .and_then(serde_json::Value::as_array)
        .expect("golden carries pairs array");
    assert_eq!(
        g_tools.len(),
        usize::try_from(
            golden
                .get("tool_count")
                .and_then(serde_json::Value::as_u64)
                .expect("golden carries tool_count")
        )
        .expect("tool_count fits usize"),
        "golden tool_count disagrees with its own tools array"
    );
    let expected_pair_count = analysis.tools.len() * (analysis.tools.len() - 1) / 2;
    assert_eq!(
        g_pairs.len(),
        expected_pair_count,
        "golden carries {expected_pair_count}-pair matrix size mismatch (got {})",
        g_pairs.len()
    );
    for pair in g_pairs {
        let comps = pair.as_array().expect("pair is an array");
        assert_eq!(comps.len(), 5, "pair row must be [a, b, nsim, dsim, ssim]");
        for comp in &comps[2..] {
            let v = comp.as_f64().expect("component is numeric");
            assert!(
                (0.0..=1.0).contains(&v),
                "pair component {v} outside [0, 1] — corrupt golden"
            );
        }
    }

    // Content drift: REPORTED finding-style, never failed (deliberate fold
    // landings show up here; byte-exact freezing is surface_snapshots' job).
    let mut findings = Vec::new();
    if g_bill != analysis.bill_bytes {
        let delta = analysis.bill_bytes as f64 - g_bill as f64;
        let pct = delta / g_bill as f64 * 100.0;
        findings.push(format!(
            "BILL DRIFT: golden {g_bill} B -> live {} B (Δ {delta:+.0} B, {pct:+.2}%); \
             tokens_est {}/{}. May be a deliberate fold landing — refresh with \
             {REGEN_ENV}=1 and record the delta.",
            analysis.bill_bytes,
            analysis.tokens_est_ceiled,
            golden
                .get("tokens_est_ceiled")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        ));
    }
    let live_props: BTreeMap<&str, &BTreeSet<String>> = analysis
        .tools
        .iter()
        .map(|t| (t.name.as_str(), &t.props))
        .collect();
    for record in g_tools {
        let name = record
            .get("name")
            .and_then(serde_json::Value::as_str)
            .expect("tool record carries name");
        let live_rec = analysis.tools.iter().find(|t| t.name == name);
        match live_rec {
            None => findings.push(format!("TOOL GONE since golden: `{name}`")),
            Some(rec) => {
                let g_count = usize::try_from(
                    record
                        .get("desc_token_count")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or_default(),
                )
                .unwrap_or_default();
                if g_count != rec.desc_token_count {
                    findings.push(format!(
                        "DESC DRIFT: `{name}` description token count {g_count} -> {}",
                        rec.desc_token_count
                    ));
                }
                let g_props: BTreeSet<String> = record
                    .get("props")
                    .and_then(serde_json::Value::as_array)
                    .map_or_default(|a| {
                        a.iter()
                            .map(|v| v.as_str().unwrap_or_default().to_owned())
                            .collect()
                    });
                if g_props != *live_props.get(name).copied().unwrap_or(&BTreeSet::new()) {
                    findings.push(format!(
                        "PROPS DRIFT: `{name}` props changed (golden {:?} -> live {:?})",
                        g_props, rec.props
                    ));
                }
            }
        }
    }
    for rec in &analysis.tools {
        if !g_tools
            .iter()
            .any(|g| g.get("name").and_then(serde_json::Value::as_str) == Some(rec.name.as_str()))
        {
            findings.push(format!("TOOL ADDED since golden: `{}`", rec.name));
        }
    }
    // Flagged-pair movement under the rule, golden components vs live.
    let golden_flags: BTreeSet<(String, String)> = g_pairs
        .iter()
        .filter_map(|pair| {
            let comps = pair.as_array()?;
            let dsim = comps.get(3)?.as_f64()?;
            let nsim = comps.get(2)?.as_f64()?;
            (dsim >= DSIM_FLAG && nsim >= NSIM_FLAG)
                .then(|| Some((comps[0].as_str()?.to_owned(), comps[1].as_str()?.to_owned())))
                .flatten()
        })
        .collect();
    let newly_flagged: Vec<_> = analysis.flagged.difference(&golden_flags).collect();
    let unflagged: Vec<_> = golden_flags.difference(&analysis.flagged).collect();
    if !newly_flagged.is_empty() {
        findings.push(format!(
            "NEWLY FLAGGED pairs ({}): {}",
            newly_flagged.len(),
            newly_flagged
                .iter()
                .map(|(a, b)| format!("{a} ↔ {b}"))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    if !unflagged.is_empty() {
        findings.push(format!(
            "UNFLAGGED pairs ({}): {}",
            unflagged.len(),
            unflagged
                .iter()
                .map(|(a, b)| format!("{a} ↔ {b}"))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }

    if findings.is_empty() {
        println!(
            "registry bill CLEAN: {} B (tokens_est ≈ {}) across {} tools; \
             {} flagged pairs, meanC {:.4}",
            analysis.bill_bytes,
            analysis.tokens_est_ceiled,
            analysis.tools.len(),
            analysis.p_flag,
            analysis.mean_c
        );
    } else {
        println!(
            "\n=== SURFACE-EVAL FINDINGS (reported, not failed) ===\n{}\n=== end findings — \
             deliberate? refresh with {REGEN_ENV}=1 ===\n",
            findings.join("\n")
        );
    }
}

// ---------------------------------------------------------------------------
// Test 4 — resources census vs recorded baseline sections
// ---------------------------------------------------------------------------

/// The resources surface is measured like the tool surface: a listing
/// census (entry count, projection bytes, metadata completeness) plus
/// per-URI liveness and served bytes, persisted as a `resources` section
/// in both `baseline/registry.json` and `baseline/metrics.json` with an
/// advisory band.
///
/// Hard gates (surface regressions): every registry-declared static URI
/// stays listed, every entry keeps a non-empty name and description, and
/// every listed URI stays readable (the census builder panics on an
/// unreadable URI). Numeric drift is REPORTED finding-style — the page
/// registry will change counts deliberately; regenerate with
/// `UPDATE_BASELINE=1` and review the diff.
#[test]
fn resources_census_matches_baseline() {
    let live = resources_census_value();
    let entries = live["entries"].as_array().expect("entries array");
    let uris: BTreeSet<&str> = entries
        .iter()
        .filter_map(|entry| entry["uri"].as_str())
        .collect();
    for static_uri in static_resource_uris() {
        assert!(
            uris.contains(static_uri.as_str()),
            "static resource `{static_uri}` vanished from the listing: {uris:?}"
        );
    }
    for entry in entries {
        let uri = entry["uri"].as_str().unwrap_or_default();
        assert!(
            entry["name"].as_str().is_some_and(|name| !name.is_empty()),
            "`{uri}` carries no listing name (metadata completeness)"
        );
        assert!(
            entry["description_bytes"].as_u64().unwrap_or(0) > 0,
            "`{uri}` carries no listing description (metadata completeness)"
        );
        assert!(
            entry["served_bytes"].as_u64().unwrap_or(0) > 0,
            "`{uri}` served zero bytes (liveness)"
        );
    }
    assert_eq!(
        usize::try_from(
            live["entry_count"]
                .as_u64()
                .expect("census carries entry_count")
        )
        .expect("entry_count fits usize"),
        entries.len(),
        "census entry_count disagrees with its own entries array"
    );

    // The recorded sections must exist in both goldens (recorded baseline
    // is the acceptance) and are structurally consistent with the live
    // census; numeric drift is reported, never failed.
    let mut drift = Vec::new();
    for golden_file in ["registry.json", "metrics.json"] {
        let path = baseline_dir().join(golden_file);
        let text = fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!("baseline golden {} unreadable ({error})", path.display())
        });
        let golden: serde_json::Value =
            serde_json::from_str(&text).expect("baseline golden parses as JSON");
        let Some(recorded) = golden.get("resources") else {
            // In update mode the single-writer tests add the section in
            // the same run (parallel order is not guaranteed); the next
            // run proves the recorded baseline.
            if update_requested() {
                println!(
                    "{REGEN_ENV}=1: {golden_file} will carry the resources census after this run"
                );
                continue;
            }
            panic!(
                "{golden_file} carries no `resources` census section — record with \
                 {REGEN_ENV}=1 cargo test -p nask-mcp --test surface_eval"
            );
        };
        assert_eq!(
            recorded
                .get("static_count")
                .and_then(serde_json::Value::as_u64),
            Some(static_resource_uris().len() as u64),
            "{golden_file}: recorded census must state the static-resource floor"
        );
        drift.extend(resources_drift(golden_file, recorded, &live));
    }
    if drift.is_empty() {
        println!(
            "resources census CLEAN: {} entries ({} static + {} template), listing {} B, \
             served {} B total",
            live["entry_count"],
            live["static_count"],
            live["template_count"],
            live["listing_bytes"],
            live["served_total_bytes"]
        );
    } else {
        println!(
            "\n=== RESOURCES CENSUS FINDINGS (reported, not failed) ===\n{}\n=== end — \
             deliberate? refresh with {REGEN_ENV}=1 ===\n",
            drift.join("\n")
        );
    }
}

// ---------------------------------------------------------------------------
// Test 3 — eval metrics vs baseline golden (drift FAILS, naming offenders)
// ---------------------------------------------------------------------------

/// Recomputed SDR / AR / MGR / `P_flag` / meanC must match the
/// `baseline/metrics.json` golden, whose measured values sit beside
/// expected-range advisory fields. Metric drift FAILS, naming the drifted
/// signals, per-case outcome diffs, and the top confusable-pair movers.
///
/// EXCEPTION: `bill_bytes` / `tokens_est_ceiled` are
/// REPORT-ONLY here — their measured drift is reported finding-style by
/// [`registry_bill_matches_baseline`] instead, never failed; their
/// expected-note and bound-shape bookkeeping is still enforced.
#[expect(
    clippy::too_many_lines,
    reason = "arrange-gate-report in one readable body; the length is the report structure"
)]
#[test]
fn eval_metrics_match_baseline() {
    let dir = eval_dir();
    let manifest = load_manifest(&dir);
    let tools = live_tools();
    let stopwords = load_stopwords(&dir);
    let analysis = analyze(&tools, &stopwords);
    let op_map = load_op_map(&dir);
    let results = simulate(&manifest, &tools, &stopwords, &op_map);
    let aggs = aggregates(&results);
    // Snapshot the committed pre-fold baseline bill before anything in
    // an UPDATE_BASELINE run can rewrite it.
    let prefold_bill = baseline_registry_bill();
    let mut live = metrics_value(&analysis, &results, &aggs, &stage_label(&op_map));
    let golden_path = baseline_dir().join("metrics.json");

    if update_requested() {
        // The resources census section rides the metrics golden too
        // (single writer — no cross-test file race).
        live["resources"] = resources_census_value();
        write_golden(&golden_path, &canonical_pretty(&live));
        let title = stage_title(&op_map);
        let digest = findings_digest(&title, prefold_bill, &analysis, &results, &aggs);
        write_golden(&baseline_dir().join("findings.md"), &digest);
        println!(
            "{REGEN_ENV}=1: wrote {} + findings digest\n\n{digest}",
            golden_path.display()
        );
    }

    let golden_text = fs::read_to_string(&golden_path).unwrap_or_else(|e| {
        panic!(
            "baseline golden {} unreadable ({e}) — capture with \
             {REGEN_ENV}=1 cargo test -p nask-mcp --test surface_eval",
            golden_path.display()
        )
    });
    let golden: serde_json::Value =
        serde_json::from_str(&golden_text).expect("baseline metrics.json parses as JSON");

    // Every signal's expected-range fields must be recorded beside measured.
    let signals = golden
        .get("signals")
        .and_then(serde_json::Value::as_object)
        .expect("golden carries signals object")
        .clone();
    assert!(
        !signals.is_empty(),
        "golden signals object is empty — expected-range bookkeeping was stripped"
    );
    let any_bounds = signals.values().any(|s| {
        s.get("expected_min")
            .and_then(serde_json::Value::as_f64)
            .is_some()
            || s.get("expected_max")
                .and_then(serde_json::Value::as_f64)
                .is_some()
    });
    assert!(
        any_bounds,
        "no golden signal carries numeric expected bounds — expected_range bookkeeping was stripped"
    );

    let live_signals = live
        .get("signals")
        .and_then(serde_json::Value::as_object)
        .expect("live metrics carry signals")
        .clone();
    let mut drift: Vec<String> = Vec::new();
    for (name, golden_signal) in &signals {
        let Some(live_signal) = live_signals.get(name) else {
            drift.push(format!("signal `{name}` vanished from live computation"));
            continue;
        };
        // Advisory bookkeeping must stay recorded: every signal keeps a
        // non-empty expected_note, its bound SHAPE is stable vs the golden
        // (approximation signals legitimately carry none), and at least one
        // signal carries numeric expectation bounds at all.
        let note = golden_signal
            .get("expected_note")
            .and_then(serde_json::Value::as_str)
            .expect("every golden signal carries an expected_note");
        assert!(
            !note.is_empty(),
            "signal `{name}` lost its expected_note advisory field"
        );
        let g_min = golden_signal
            .get("expected_min")
            .and_then(serde_json::Value::as_f64);
        let g_max = golden_signal
            .get("expected_max")
            .and_then(serde_json::Value::as_f64);
        let l_min = live_signal
            .get("expected_min")
            .and_then(serde_json::Value::as_f64);
        let l_max = live_signal
            .get("expected_max")
            .and_then(serde_json::Value::as_f64);
        assert!(
            g_min.is_some() == l_min.is_some() && g_max.is_some() == l_max.is_some(),
            "signal `{name}` changed its expected-range shape: golden min/max = {g_min:?}/{g_max:?}, live {l_min:?}/{l_max:?}"
        );
        // Report-only signals: measured bill drift is a
        // legitimate deliberate fold landing, reported finding-style by
        // `registry_bill_matches_baseline`; the bookkeeping above is what
        // this gate enforces for them.
        if REPORT_ONLY_SIGNALS.contains(&name.as_str()) {
            continue;
        }

        let g_meas = golden_signal
            .get("measured")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(f64::NAN);
        let l_meas = live_signal
            .get("measured")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(f64::NAN);
        if (g_meas - l_meas).abs() > FLOAT_EPS {
            drift.push(format!(
                "signal `{name}` drifted: golden {g_meas} -> live {l_meas}"
            ));
        }
    }
    for name in live_signals.keys() {
        assert!(
            signals.contains_key(name),
            "live signal `{name}` has no golden counterpart — regenerate the baseline deliberately"
        );
    }

    // Per-case outcomes: the per-case diff finding surface for folds.
    let golden_cases: BTreeMap<String, serde_json::Value> = golden
        .get("cases")
        .and_then(serde_json::Value::as_array)
        .expect("golden carries cases array")
        .iter()
        .map(|c| {
            (
                c.get("id")
                    .and_then(serde_json::Value::as_str)
                    .expect("case id")
                    .to_owned(),
                c.clone(),
            )
        })
        .collect();
    for result in &results {
        let Some(g_case) = golden_cases.get(&result.case.id) else {
            drift.push(format!("case `{}` absent from golden", result.case.id));
            continue;
        };
        let g_outcome = g_case
            .get("outcome")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if g_outcome != result.outcome.label() {
            drift.push(format!(
                "case `{}` outcome drifted: {g_outcome} -> {} (winner {:?}, expect `{}`)",
                result.case.id,
                result.outcome.label(),
                result.winners,
                result.case.expect_tool
            ));
        } else if result.outcome == Outcome::Unique {
            let g_winner = g_case
                .get("winners")
                .and_then(serde_json::Value::as_array)
                .and_then(|w| w.first())
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if g_winner != result.winners[0] {
                drift.push(format!(
                    "case `{}` winner drifted: `{g_winner}` -> `{}`",
                    result.case.id, result.winners[0]
                ));
            }
        }
    }

    // Flagged-pair set drift with the top movers named (mutation-probe surface).
    let golden_flags: BTreeSet<(String, String)> = golden
        .get("flagged_pairs")
        .and_then(serde_json::Value::as_array)
        .map_or_default(|pairs| {
            pairs
                .iter()
                .filter_map(|p| {
                    Some((
                        p.get("a")?.as_str()?.to_owned(),
                        p.get("b")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        });
    let gained: Vec<&(String, String)> = analysis.flagged.difference(&golden_flags).collect();
    let lost: Vec<&(String, String)> = golden_flags.difference(&analysis.flagged).collect();
    for (a, b) in &gained {
        drift.push(format!("NEWLY FLAGGED pair: {a} ↔ {b}"));
    }
    for (a, b) in &lost {
        drift.push(format!("UNFLAGGED pair: {a} ↔ {b}"));
    }

    // Top dsim movers naming the perturbed neighborhood.
    let golden_dsims: BTreeMap<(String, String), f64> = golden
        .get("flagged_pairs")
        .and_then(serde_json::Value::as_array)
        .map_or_default(|pairs| {
            pairs
                .iter()
                .filter_map(|p| {
                    Some((
                        (
                            p.get("a")?.as_str()?.to_owned(),
                            p.get("b")?.as_str()?.to_owned(),
                        ),
                        p.get("dsim")?.as_f64()?,
                    ))
                })
                .collect()
        });
    let mut movers: Vec<(f64, String)> = analysis
        .pairs
        .iter()
        .filter_map(|p| {
            let key = (p.a.clone(), p.b.clone());
            golden_dsims
                .get(&key)
                .map(|g| ((p.dsim - g).abs(), format!("{} ↔ {}", p.a, p.b)))
        })
        .collect();
    movers.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mover_names: Vec<String> = movers
        .iter()
        .filter(|(d, _)| *d > FLOAT_EPS)
        .take(5)
        .map(|(d, n)| format!("{n} (Δdsim {d:.4})"))
        .collect();
    if !mover_names.is_empty() {
        drift.push(format!(
            "top description-similarity movers: {}",
            mover_names.join("; ")
        ));
    }

    assert!(
        drift.is_empty(),
        "\neval metrics drifted from the baseline golden ({} drift(s)):\n\n{}\n\n\
         If the drift is a DELIBERATE surface change, refresh in the SAME PR: \
         {REGEN_ENV}=1 cargo test -p nask-mcp --test surface_eval and review the \
         baseline/ diff + findings digest.",
        drift.len(),
        drift.join("\n"),
    );
}

#[test]
fn op_map_discriminators_are_live_tool_routes() {
    let dir = eval_dir();
    let op_map = load_op_map(&dir);
    let tools = live_tools();
    let by_name: BTreeMap<&str, &Tool> = tools
        .iter()
        .map(|tool| (tool.name.as_ref(), tool))
        .collect();
    for (old_name, route) in &op_map.map {
        assert!(
            !route.op.is_empty(),
            "op_map route `{old_name}` must carry a non-empty op discriminator"
        );
        let target = by_name.get(route.tool.as_str()).unwrap_or_else(|| {
            panic!(
                "op_map route `{old_name}` targets unknown tool `{}`",
                route.tool
            )
        });
        let const_routed = variant_properties(target, &route.op).is_some();
        let scope_routed = scope_values(target).iter().any(|value| value == &route.op);
        assert!(
            const_routed || scope_routed,
            "op_map route `{old_name}` -> `{}` op `{}` is not a live schema discriminator",
            route.tool,
            route.op
        );
    }
}
