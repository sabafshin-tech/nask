// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Embedded block validation: fenced blocks whose language
//! renders as part of the markdown — mermaid, katex/math, plantuml, gantt —
//! are validated so rendering failures are reported to the
//! agent editing the document.
//!
//! # Two validation modes (`nask.yaml` `lint.blocks:`)
//!
//! The mode is config-gated per vault. Default `heuristic`, flip to
//! `strict` when merman-analysis
//! 0.8.0 stable lands AND nask ships its first beta.
//!
//! | mode | validators | cost |
//! | --- | --- | --- |
//! | `heuristic` (default) | fast **structural** checks (see the table below) | no parser machinery |
//! | `strict` | **official parsers**: merman-analysis for mermaid/gantt, katex-rs for katex/math; plantuml stays structural (no Rust parser exists) | one `Analyzer`/`KatexContext` per lint run (~10 ms debug, measured) |
//!
//! Strict findings map onto [`BlockFinding::diagnostics`] with the
//! parser's own rule ids, severities (Error → error, Warning/Info/Hint →
//! warning) and source spans offset to document positions; the heuristic
//! path is unchanged and produces no diagnostics.
//!
//! # What the heuristic checks (and its limits)
//!
//! None of these languages has a mature pure-Rust syntax validator in the
//! heuristic path, so those checks are **structural**: they catch the
//! failures agents actually introduce (missing terminators, unbalanced
//! delimiters, bogus diagram keywords) with a low false-positive rate, and
//! every failure message states the rendering impact ("this block will
//! not render: ...").
//!
//! | language | checked | not checked (limits) |
//! | --- | --- | --- |
//! | `plantuml` | first non-blank line is `@startuml` (with optional name), last non-blank line is `@enduml` | UML syntax inside the diagram; puml's preprocessor directives |
//! | `katex` / `math` | even `$`/`$$` count, no dangling `\begin{env}` (stacked), brace-pair count heuristic | real `KaTeX` parsing (JS); LaTeX semantics; escaped `\$` handling beyond the common `\\$` |
//! | `mermaid` | non-empty after `%%` comments; first token is a known diagram type (e.g. `graph`, `flowchart`, `sequenceDiagram`, `gantt`); `graph`/`flowchart` carries a direction | node/edge syntax; JS mermaid parser (optional `mmdc` external validation is out of scope) |
//! | `gantt` | first token is `gantt` | mermaid-gantt task/date syntax |
//!
//! An unterminated fence is its own failure: the block swallows the rest of
//! the document, so every renderer mis-parses from the opening fence on.

use crate::codeblock::{CodeBlock, codeblocks};
use crate::config::render_value;
use crate::lint::Severity;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Typed block errors: the house rule bans
/// `Result<_, String>` — a domain failure is a named variant with the
/// stable prose carried in the variant, never an anonymous string.
/// Display output is byte-identical to the pre-typing messages, so
/// every rendered finding stays stable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BlockError {
    /// An explicit `lint.blocks` value that is neither `strict` nor
    /// `heuristic` ([`parse_blocks_mode`]).
    #[error("unknown lint.blocks value {value:?} (valid: strict, heuristic)")]
    UnknownMode {
        /// The offending `lint.blocks` value.
        value: String,
    },
    /// A structural violation one of the block validators found. The
    /// message is the validator's composed prose — the same text the
    /// finding path renders.
    #[error("{message}")]
    Invalid {
        /// The validator's message.
        message: String,
    },
}

/// Fenced languages validated by [`validate_blocks`].
pub const RENDER_LANGS: &[&str] = &["mermaid", "katex", "math", "plantuml", "gantt"];

/// The embedded-block parser mode (`nask.yaml` `lint.blocks:`).
///
/// Default `heuristic`; `strict` runs the official parsers. Unknown config
/// values are rejected loudly by [`parse_blocks_mode`] — a silent fallback
/// would hide a typo'd opt-in from the vault owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlockParserMode {
    /// The fast structural validators (default).
    #[default]
    Heuristic,
    /// merman-analysis (mermaid/gantt) + katex-rs (katex/math) with
    /// parser diagnostics and source spans; plantuml stays structural.
    Strict,
}

/// Parse the `lint.blocks` value from a nask.yaml document. A missing
/// `lint:`/`blocks:` key (or an unparseable document) yields the
/// [`BlockParserMode::Heuristic`] default; a present value that is not a
/// string, or an explicit unknown string, is a loud error listing the
/// valid modes — matching the "unknown value → loud error" contract of
/// the `lint.blocks` gate.
///
/// # Errors
///
/// [`BlockError::UnknownMode`] when a present `lint.blocks` value is not
/// `strict` or `heuristic` (a non-string value included).
pub fn parse_blocks_mode(text: &str) -> Result<BlockParserMode, BlockError> {
    let Ok(mapping): Result<serde_yaml::Mapping, _> = serde_yaml::from_str(text) else {
        return Ok(BlockParserMode::Heuristic);
    };
    let Some(lint) = mapping
        .get(serde_yaml::Value::String("lint".to_string()))
        .and_then(serde_yaml::Value::as_mapping)
    else {
        return Ok(BlockParserMode::Heuristic);
    };
    let Some(blocks) = lint.get(serde_yaml::Value::String("blocks".to_string())) else {
        return Ok(BlockParserMode::Heuristic);
    };
    let serde_yaml::Value::String(value) = blocks else {
        return Err(BlockError::UnknownMode {
            value: render_value(blocks),
        });
    };
    match value.as_str() {
        "strict" => Ok(BlockParserMode::Strict),
        "heuristic" => Ok(BlockParserMode::Heuristic),
        other => Err(BlockError::UnknownMode {
            value: other.to_string(),
        }),
    }
}

/// One validated embedded block: how it renders, or why it will not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BlockFinding {
    /// 1-based index in document order (matches `codeblock list`).
    pub index: usize,
    /// The block language as written on the fence (mermaid, katex, math,
    /// plantuml, gantt).
    pub lang: String,
    /// 1-based document line of the opening fence.
    pub start_line: usize,
    /// 1-based document line of the closing fence (or last content line
    /// for an unterminated block).
    pub end_line: usize,
    /// Whether the block passed validation.
    pub pass: bool,
    /// Rendering-impact message on failure ("this block will not render:
    /// ..."), `None` on success.
    pub message: Option<String>,
    /// Parser-mode diagnostics with document positions (strict mode
    /// only; empty in heuristic mode and for unterminated fences).
    #[serde(default)]
    pub diagnostics: Vec<BlockDiagnostic>,
}

/// One parser diagnostic mapped onto the document (strict mode).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BlockDiagnostic {
    /// The parser's rule id (`merman.parse.diagram_parse`, ...) or
    /// `katex.parse` / `plantuml.structural`.
    pub rule: String,
    /// Severity from the parser: merman Error → error, Warning/Info/Hint
    /// → warning; katex `ParseError` → error.
    pub severity: Severity,
    /// 1-based document line (block content offset by the opening fence);
    /// `0` is never emitted here (a missing parser position maps to the
    /// first content line).
    pub line: usize,
    /// 1-based document column; `0` when the diagnostic covers a whole
    /// line.
    pub column: usize,
    /// What is wrong, in the parser's own words.
    pub message: String,
}

/// The official-parser machinery for strict block validation. Built once
/// per [`validate_blocks_in_mode`] call (per document) and shared across
/// that document's blocks: `Analyzer::new()` (merman) measured ~8 ms and
/// `KatexContext::default()` ~2 ms in debug builds, so per-*block*
/// construction would dominate; per-document construction is the
/// narrowest acceptable granularity at this scale.
struct StrictParsers {
    analyzer: merman_analysis::Analyzer,
    katex_ctx: katex::KatexContext,
    katex_settings: katex::Settings,
}

impl StrictParsers {
    fn new() -> Self {
        Self {
            analyzer: merman_analysis::Analyzer::new(),
            katex_ctx: katex::KatexContext::default(),
            // throw_on_error: any parse problem is an error, never a
            // rendered error span; strict: non-standard LaTeX is an
            // error; trust: no URL/style/dangerous-input allowances.
            katex_settings: katex::Settings::builder()
                .throw_on_error(true)
                .strict(katex::StrictSetting::Mode(katex::StrictMode::Error))
                .trust(katex::TrustSetting::Bool(false))
                .build(),
        }
    }

    /// merman-analysis over a mermaid/gantt block: `payload.valid` is the
    /// pass decision; every diagnostic maps to a [`BlockDiagnostic`] with
    /// its severity and span offset to document lines. Comment-only
    /// diagrams pass without consulting merman.
    fn validate_mermaid(
        &self,
        content: &str,
        block_start_line: usize,
    ) -> (bool, Vec<BlockDiagnostic>) {
        if is_comment_only_mermaid(content) {
            return (true, Vec::new());
        }
        let payload = self.analyzer.analyze(content);
        let diagnostics = payload
            .diagnostics
            .iter()
            .map(|diagnostic| BlockDiagnostic {
                rule: diagnostic.id.clone(),
                severity: match diagnostic.severity {
                    merman_analysis::DiagnosticSeverity::Error => Severity::Error,
                    merman_analysis::DiagnosticSeverity::Warning
                    | merman_analysis::DiagnosticSeverity::Info
                    | merman_analysis::DiagnosticSeverity::Hint => Severity::Warning,
                },
                line: block_start_line + diagnostic.span.as_ref().map_or(1, |span| span.line),
                column: diagnostic.span.as_ref().map_or(0, |span| span.column),
                message: diagnostic.message.clone(),
            })
            .collect();
        (payload.valid, diagnostics)
    }

    /// katex-rs over a katex/math block: a `ParseError` is one error
    /// diagnostic positioned at the error's byte offset (line/column
    /// within the trimmed content, offset to document lines); a missing
    /// position maps to the first content line. An empty block keeps
    /// nask's explicit "empty math block" error in both modes (it has no
    /// rendering value, matching mermaid's no-diagram error).
    fn validate_katex(
        &self,
        content: &str,
        block_start_line: usize,
    ) -> (bool, Vec<BlockDiagnostic>) {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return (
                false,
                vec![BlockDiagnostic {
                    rule: "katex.empty".to_string(),
                    severity: Severity::Error,
                    line: block_start_line + 1,
                    column: 0,
                    message: "empty math block".to_string(),
                }],
            );
        }
        match katex::render_to_string(&self.katex_ctx, trimmed, &self.katex_settings) {
            Ok(_) => (true, Vec::new()),
            Err(error) => {
                let (line, column) = error
                    .position()
                    .map_or((block_start_line + 1, 0), |offset| {
                        position_in_content(trimmed, offset, block_start_line)
                    });
                (
                    false,
                    vec![BlockDiagnostic {
                        rule: "katex.parse".to_string(),
                        severity: Severity::Error,
                        line,
                        column,
                        message: error.to_string(),
                    }],
                )
            }
        }
    }
}

/// Byte offset (into `content`) → 1-based (document line, column):
/// content line 1 sits on the document line after the opening fence.
fn position_in_content(content: &str, offset: usize, block_start_line: usize) -> (usize, usize) {
    let before = &content[..offset.min(content.len())];
    let line = before.bytes().filter(|b| *b == b'\n').count() + 1;
    let column = before
        .rsplit('\n')
        .next()
        .map_or(1, |s| s.chars().count() + 1);
    (block_start_line + line, column)
}

/// Whether every non-blank line of `content` is a mermaid comment
/// (`%%`-prefixed) — the comment-only diagram case.
fn is_comment_only_mermaid(content: &str) -> bool {
    let significant: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    !significant.is_empty() && significant.iter().all(|line| line.starts_with("%%"))
}

/// Validate every embedded-render fenced block in a document.
///
/// Returns one report per block whose language is in [`RENDER_LANGS`];
/// other languages (rust, python, ...) are not validated and produce no
/// report. Unterminated fences are reported as failures regardless of
/// language.
#[must_use]
pub fn validate_blocks(doc: &str) -> Vec<BlockFinding> {
    validate_blocks_in_mode(doc, BlockParserMode::Heuristic)
}

/// Validate every embedded-render fenced block under the given parser
/// mode: [`BlockParserMode::Heuristic`] keeps the fast structural
/// validators; [`BlockParserMode::Strict`] runs the official parsers
/// (merman-analysis for mermaid/gantt, katex-rs for katex/math) and maps
/// their diagnostics onto [`BlockFinding::diagnostics`] with document
/// positions.
#[must_use]
pub fn validate_blocks_in_mode(doc: &str, mode: BlockParserMode) -> Vec<BlockFinding> {
    let strict = (mode == BlockParserMode::Strict).then(StrictParsers::new);
    codeblocks(doc)
        .into_iter()
        .filter(|block| RENDER_LANGS.contains(&block.lang.as_str()) || !block.closed)
        .map(|block| validate_block(block, strict.as_ref()))
        .collect()
}

/// Validate one fenced block.
fn validate_block(block: CodeBlock, strict: Option<&StrictParsers>) -> BlockFinding {
    if !block.closed {
        return BlockFinding {
            index: block.index,
            lang: block.lang,
            start_line: block.start_line,
            end_line: block.end_line,
            pass: false,
            message: Some(format!(
                "this block will not render: code fence is never closed (the rest of the document is treated as code) — closing fence expected after line {}",
                block.end_line
            )),
            diagnostics: Vec::new(),
        };
    }
    // Strict mode dispatches to the official parsers; the heuristic path
    // below is unchanged.
    if let Some(parsers) = strict {
        return validate_block_strict(&block, parsers);
    }
    let outcome = match block.lang.as_str() {
        "plantuml" => validate_plantuml(&block.content),
        "katex" | "math" => validate_latex_math(&block.content),
        "mermaid" | "gantt" => validate_mermaid(&block.content),
        // Fences are filtered above; anything else is not validated.
        _ => Ok(()),
    };
    let (pass, message) = match outcome {
        Ok(()) => (true, None),
        Err(error) => (
            false,
            Some(format!(
                "this block will not render: {error} (block {})",
                block.index
            )),
        ),
    };
    BlockFinding {
        index: block.index,
        lang: block.lang,
        start_line: block.start_line,
        end_line: block.end_line,
        pass,
        message,
        diagnostics: Vec::new(),
    }
}

/// The strict-mode validator: plantuml stays structural (no
/// Rust parser with UML semantics exists); mermaid/gantt go through
/// merman-analysis and katex/math through katex-rs. The failure message
/// reuses the heuristic convention (the first error diagnostic's text);
/// the full diagnostic set (severities + positions) rides on
/// [`BlockFinding::diagnostics`].
fn validate_block_strict(block: &CodeBlock, parsers: &StrictParsers) -> BlockFinding {
    let (pass, diagnostics) = match block.lang.as_str() {
        "plantuml" => match validate_plantuml(&block.content) {
            Ok(()) => (true, Vec::new()),
            Err(error) => (
                false,
                vec![BlockDiagnostic {
                    rule: "plantuml.structural".to_string(),
                    severity: Severity::Error,
                    line: block.start_line + 1,
                    column: 0,
                    message: error.to_string(),
                }],
            ),
        },
        "katex" | "math" => parsers.validate_katex(&block.content, block.start_line),
        "mermaid" | "gantt" => parsers.validate_mermaid(&block.content, block.start_line),
        // Fences are filtered above; anything else is not validated.
        _ => (true, Vec::new()),
    };
    let message = if pass {
        None
    } else {
        let detail = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.severity == Severity::Error)
            .map_or("the block does not parse", |diagnostic| {
                diagnostic.message.as_str()
            });
        Some(format!(
            "this block will not render: {detail} (block {})",
            block.index
        ))
    };
    BlockFinding {
        index: block.index,
        lang: block.lang.clone(),
        start_line: block.start_line,
        end_line: block.end_line,
        pass,
        message,
        diagnostics,
    }
}

/// Wrap the validators' composed prose in the typed channel: the
/// message is the same text the finding path has always rendered.
fn invalid(message: impl Into<String>) -> BlockError {
    BlockError::Invalid {
        message: message.into(),
    }
}

/// Structural plantuml check: `@startuml` on the first non-blank line and
/// `@enduml` on the last non-blank line (both may carry trailing content).
fn validate_plantuml(content: &str) -> Result<(), BlockError> {
    let significant: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let Some(first) = significant.first() else {
        return Err(invalid(
            "empty plantuml diagram (expected @startuml ... @enduml)",
        ));
    };
    if !first.starts_with("@startuml") {
        return Err(invalid(format!(
            "missing @startuml (first line is {first:?})"
        )));
    }
    let Some(last) = significant.last() else {
        return Err(invalid("empty plantuml diagram"));
    };
    if !last.starts_with("@enduml") {
        return Err(invalid(format!(
            "missing @enduml (last line is {last:?}) — the diagram is cut off"
        )));
    }
    Ok(())
}

/// Structural LaTeX math check (katex/math): even `$` count, `$$` display
/// markers balanced, `\begin{env}`/`\end{env}` stacked, gross brace-count
/// imbalance. Deliberately heuristic — see module docs.
fn validate_latex_math(content: &str) -> Result<(), BlockError> {
    let text = content.trim();
    if text.is_empty() {
        return Err(invalid("empty math block"));
    }
    let dollars = text.matches('$').count();
    if !dollars.is_multiple_of(2) {
        return Err(invalid(format!(
            "unbalanced $ (odd count: {dollars}) — the math renderer needs paired delimiters"
        )));
    }
    let mut env_stack: Vec<&str> = Vec::new();
    let mut opens = 0usize;
    let mut closes = 0usize;
    let mut rest = text;
    while let Some(pos) = rest.find('\\') {
        let tail = &rest[pos..];
        let command: String = tail
            .chars()
            .skip(1)
            .take_while(char::is_ascii_alphabetic)
            .collect();
        if command == "begin" || command == "end" {
            let Some(open) = tail.find('{') else {
                break;
            };
            let Some(close) = tail[open..].find('}') else {
                break;
            };
            let env = &tail[open + 1..open + close];
            if command == "begin" {
                env_stack.push(env);
            } else if env_stack.pop() != Some(env) {
                return Err(invalid(format!(
                    "dangling \\end{{{env}}} (or mismatched \\begin/\\end pair) — the renderer cannot close the environment"
                )));
            }
            rest = &tail[open + close + 1..];
            continue;
        }
        // Skip a single non-letter char after the backslash (escape).
        rest = tail.chars().next().map_or("", |c| &tail[c.len_utf8()..]);
    }
    if !env_stack.is_empty() {
        return Err(invalid(format!(
            "dangling \\begin{{{}}} (no matching \\end) — the renderer cannot close the environment",
            env_stack.pop().unwrap_or_default()
        )));
    }
    for c in text.chars() {
        match c {
            '{' => opens += 1,
            '}' => closes += 1,
            _ => {}
        }
    }
    if opens.abs_diff(closes) > 4 {
        return Err(invalid(format!(
            "unbalanced braces ({opens} {{ vs {closes} }}) — the renderer will cut the math off"
        )));
    }
    Ok(())
}

/// Known mermaid diagram type keywords (first significant token). The
/// list covers current mermaid renderers; an unknown first token makes
/// mermaid fail with "Diagram type not supported".
const MERMAID_TYPES: &[&str] = &[
    "architecture-beta",
    "block-beta",
    "C4Context",
    "C4Container",
    "C4Component",
    "C4Dynamic",
    "C4Deployment",
    "classDiagram",
    "classDiagram-v2",
    "erDiagram",
    "flowchart",
    "gantt",
    "gitGraph",
    "graph",
    "info",
    "journey",
    "kanban",
    "mindmap",
    "packet-beta",
    "pie",
    "quadrantChart",
    "requirementDiagram",
    "sankey-beta",
    "sequenceDiagram",
    "stateDiagram",
    "stateDiagram-v2",
    "timeline",
    "xychart-beta",
    "zenuml",
];

/// The direction keywords `graph`/`flowchart` require.
const GRAPH_DIRECTIONS: &[&str] = &["BT", "LR", "RL", "TB", "TD"];

/// Structural mermaid check (mermaid and gantt): a known diagram type
/// first, then at least one content line. `graph`/`flowchart` must carry
/// a direction. `%%` comment lines are skipped before reading the type.
/// A comment-only diagram is valid without a type line — the same
/// exemption the strict path applies via [`is_comment_only_mermaid`];
/// filtering `%%` lines alone would leave an "empty diagram" error.
fn validate_mermaid(content: &str) -> Result<(), BlockError> {
    if is_comment_only_mermaid(content) {
        return Ok(());
    }
    let significant: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("%%"))
        .collect();
    let Some(first) = significant.first() else {
        return Err(invalid("empty diagram (mermaid needs a diagram type)"));
    };
    let first_token = first.split_whitespace().next().unwrap_or_default();
    if !MERMAID_TYPES.contains(&first_token) {
        let valid = MERMAID_TYPES.join(", ");
        return Err(invalid(format!(
            "unknown or missing diagram type ({first_token:?} — mermaid renders \"Diagram type not supported\"); valid types: {valid}"
        )));
    }
    if matches!(first_token, "graph" | "flowchart") {
        let direction = first.split_whitespace().nth(1).unwrap_or_default();
        if !GRAPH_DIRECTIONS.contains(&direction) {
            return Err(invalid(format!(
                "{first_token} needs a direction (TD, LR, RL, TB or BT) — found {direction:?}"
            )));
        }
    }
    if significant.len() < 2 {
        return Err(invalid("empty diagram (no statements after the type line)"));
    }
    Ok(())
}
