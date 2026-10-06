//! Query DSL parser and tantivy query compiler.
//!
//! Implements an Obsidian-aligned query DSL with field:value frontmatter
//! scoping, boolean AND/OR/NOT with parentheses, phrase queries, and
//! markdown-structure operators (`section:`, `links:`, `code:`).
//!
//! # Grammar (v1)
//!
//! ```text
//! query    := or_expr
//! or_expr  := and_expr ("OR" and_expr)*
//! and_expr := not_expr (not_expr)*            // implicit AND (space)
//! not_expr := "NOT"? atom | "-" atom
//! atom     := "(" or_expr ")"
//!           | field ":" value                  // type:adr, status:draft
//!           | section ":" quoted_str           // section:"Title"
//!           | links ":" ("[[" target "]]" | quoted_str)
//!           | code ":" term                    // code:rust
//!           | '"' phrase '"'                   // exact phrase
//!           | term                              // bare word → body+title
//!
//! field    := type | status | tags | priority | path | id
//!           | title | body | heading | section | links | code | codeblock
//!           | <declared enum field>            // e.g. severity
//!           | <state predicate>                // e.g. closed:true
//! ```
//!
//! A declared issue enum field (an `issue_fields:` entry carrying a
//! closed value set) is a queryable field: the value resolves to its
//! rank (declaration order, first = highest) and matches the ordinal the
//! index stores. A value outside the declared set is a loud error naming
//! the set.
//!
//! The six OSLC-CM state predicates (`closed`, `inProgress`, `fixed`,
//! `reviewed`, `verified`, `approved`) are boolean fields derived
//! read-only from `status`: `predicate:true` matches the statuses whose
//! derivation carries the predicate (or, for a refinement status, its
//! standard super-state), and `predicate:false` is the complement. The
//! value must be `true` or `false`; the predicate names are reserved
//! (`issue_fields:` cannot declare them).
//!
//! Implicit space is AND (higher precedence than OR). The parser is
//! hand-rolled recursive descent — no dependencies. Full-text terms and
//! phrases are compiled through tantivy's `QueryParser`; structural
//! operators and field:value pairs become term queries on the
//! corresponding index fields.
//!
//! Multi-valued structure fields (`heading:`/`section:`, `links:`,
//! `code:`/`codeblock:`) member-match: the index stores one
//! term per value, so a term query matches when any stored value equals
//! the term, and comma-separated query values expand to an OR over the
//! parts — `code:rust,python` finds documents with either language.

use std::fmt::Write as _;

use tantivy::Term;
use tantivy::query::{AllQuery, BooleanQuery, Occur, Query, QueryParser, TermQuery};
use tantivy::schema::{Field, IndexRecordOption};
use thiserror::Error;

use crate::index::IndexFields;

/// Errors from tokenization, parsing, and compilation.
#[derive(Debug, Error)]
pub enum QueryError {
    /// A syntax error at the given byte position.
    #[error("syntax error at position {pos}: {message}")]
    Syntax {
        /// 0-based byte offset in the input.
        pos: usize,
        /// Human-readable description.
        message: String,
    },
    /// The tantivy `QueryParser` rejected the full-text portion.
    #[error("invalid full-text query: {0}")]
    InvalidQuery(#[from] tantivy::query::QueryParserError),
    /// A tantivy error during compilation.
    #[error("tantivy error: {0}")]
    Tantivy(#[from] tantivy::TantivyError),
}

// ---------------------------------------------------------------------------
// Token types
// ---------------------------------------------------------------------------

/// The kind of a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// A bare word (full-text term).
    Term,
    /// A double-quoted phrase.
    Phrase,
    /// A `field:value` pair (known or unknown field).
    FieldValue,
    /// A `section:"Title"` structural operator.
    Section,
    /// A `links:[[target]]` structural operator.
    Links,
    /// A `code:rust` or `codeblock:python` structural operator.
    Code,
    /// The keyword `AND` (case-insensitive).
    And,
    /// The keyword `OR` (case-insensitive).
    Or,
    /// The keyword `NOT` or a `-` prefix.
    Not,
    /// Opening parenthesis `(`.
    LParen,
    /// Closing parenthesis `)`.
    RParen,
    /// End of input.
    Eof,
}

/// One token from the tokenizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// The kind of this token.
    pub kind: TokenKind,
    /// The raw text content (unquoted for phrases, target for links, etc.).
    pub text: String,
    /// 0-based byte offset in the source input.
    pub pos: usize,
}

// ---------------------------------------------------------------------------
// AST types
// ---------------------------------------------------------------------------

/// A parsed query expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryExpr {
    /// Match everything (empty input).
    All,
    /// A bare full-text term (matched via tantivy `QueryParser` on body+title).
    Term(String),
    /// A double-quoted phrase (exact match via tantivy `QueryParser`).
    Phrase(String),
    /// A field-scoped value: `type:adr`, `status:open`, `heading:Decision`,
    /// etc. The compiler maps the field name to the tantivy schema field.
    Field {
        /// The field name (e.g. `type`, `status`, `heading`, `section`,
        /// `links`, `code`).
        field: String,
        /// The value (e.g. `adr`, `open`, `Architecture`).
        value: String,
    },
    /// Boolean AND conjunction (implicit space or explicit `AND`).
    And(Vec<QueryExpr>),
    /// Boolean OR disjunction (explicit `OR`).
    Or(Vec<QueryExpr>),
    /// Boolean NOT negation (`NOT` or `-` prefix).
    Not(Box<QueryExpr>),
}

// ---------------------------------------------------------------------------
// Tokenizer
// ---------------------------------------------------------------------------

/// Tokenize a DSL input string. Returns tokens plus a trailing EOF token.
///
/// # Errors
///
/// [`QueryError::Syntax`] on unclosed quotes or wikilink brackets.
#[expect(
    clippy::too_many_lines,
    reason = "the lexer is one flat character-dispatch loop; splitting per-char arms into helpers would obscure the scan order"
)]
pub fn tokenize(input: &str) -> Result<Vec<Token>, QueryError> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut pos = 0usize;

    while pos < len {
        let ch = bytes[pos];

        // Whitespace
        if ch.is_ascii_whitespace() {
            pos += 1;
            continue;
        }

        // Parentheses
        if ch == b'(' {
            tokens.push(Token {
                kind: TokenKind::LParen,
                text: "(".to_string(),
                pos,
            });
            pos += 1;
            continue;
        }
        if ch == b')' {
            tokens.push(Token {
                kind: TokenKind::RParen,
                text: ")".to_string(),
                pos,
            });
            pos += 1;
            continue;
        }

        // Dash-prefix NOT: `-term` (but not `-"phrase"` or `-(expr)`)
        if ch == b'-'
            && pos + 1 < len
            && !bytes[pos + 1].is_ascii_whitespace()
            && bytes[pos + 1] != b'"'
            && bytes[pos + 1] != b'('
        {
            tokens.push(Token {
                kind: TokenKind::Not,
                text: "-".to_string(),
                pos,
            });
            pos += 1;
            continue;
        }

        // Structural operator prefixes: scan ahead to see if we're at one of
        // `section:`, `links:`, `heading:`, `code:`, `codeblock:`
        let rest = &input[pos..];
        let structural = try_structural_op(rest);
        if let Some((kind, value, advance)) = structural {
            tokens.push(Token {
                kind,
                text: value,
                pos,
            });
            pos += advance;
            continue;
        }

        // Double-quoted phrase
        if ch == b'"' {
            let start = pos;
            pos += 1; // skip opening quote
            let mut text = String::new();
            while pos < len && bytes[pos] != b'"' {
                // Decode the WHOLE UTF-8 char — `bytes[pos] as
                // char` re-interpreted multi-byte sequences as Latin-1
                // mojibake. `pos` is always a char boundary here (the scan
                // only stops on ASCII quote bytes; UTF-8 continuation
                // bytes never collide with ASCII).
                let Some(decoded) = input[pos..].chars().next() else {
                    break;
                };
                text.push(decoded);
                pos += decoded.len_utf8();
            }
            if pos >= len {
                return Err(QueryError::Syntax {
                    pos: start,
                    message: "unclosed double quote".to_string(),
                });
            }
            pos += 1; // skip closing quote
            tokens.push(Token {
                kind: TokenKind::Phrase,
                text,
                pos: start,
            });
            continue;
        }

        // Wikilink: [[target]] or [[target|alias]] (bare, not preceded by
        // links:)
        if ch == b'[' && bytes.get(pos + 1) == Some(&b'[') {
            let start = pos;
            pos += 2; // skip [[
            let mut text = String::new();
            while pos < len && !(bytes[pos] == b']' && bytes.get(pos + 1) == Some(&b']')) {
                // Char-safe decode (see the phrase arm).
                let Some(decoded) = input[pos..].chars().next() else {
                    break;
                };
                text.push(decoded);
                pos += decoded.len_utf8();
            }
            if pos >= len {
                return Err(QueryError::Syntax {
                    pos: start,
                    message: "unclosed wikilink brackets".to_string(),
                });
            }
            pos += 2; // skip ]]
            tokens.push(Token {
                kind: TokenKind::Term,
                text: format!("[[{text}]]"),
                pos: start,
            });
            continue;
        }

        // Scan a word: alphanumeric plus common punctuation (except
        // structural delimiters)
        let start = pos;
        let mut word = String::new();
        while pos < len
            && !bytes[pos].is_ascii_whitespace()
            && bytes[pos] != b'"'
            && bytes[pos] != b'('
            && bytes[pos] != b')'
        {
            // Char-safe decode (see the phrase arm).
            let Some(decoded) = input[pos..].chars().next() else {
                break;
            };
            word.push(decoded);
            pos += decoded.len_utf8();
        }

        // A quoted value continues the field token —
        // `title:"MCP tooling stress test"` is ONE field-value atom, not
        // a bare field prefix plus an unscoped phrase. Only an EMPTY
        // value after the colon
        // takes the quote continuation; a bare word value
        // (`status:draft`) is untouched. Structural operators
        // (`section:`, `links:`, …) consume their quoted values before
        // the word scan and never reach this branch.
        if bytes.get(pos) == Some(&b'"') && word.ends_with(':') && word.len() > 1 {
            pos += 1; // skip the opening quote
            word.push('"');
            while pos < len && bytes[pos] != b'"' {
                // Char-safe decode (see the phrase arm).
                let Some(decoded) = input[pos..].chars().next() else {
                    break;
                };
                word.push(decoded);
                pos += decoded.len_utf8();
            }
            if pos >= len {
                return Err(QueryError::Syntax {
                    pos: start,
                    message: "unclosed double quote".to_string(),
                });
            }
            pos += 1; // skip the closing quote
            word.push('"');
            tokens.push(Token {
                kind: TokenKind::FieldValue,
                text: word,
                pos: start,
            });
            continue;
        }

        if word.is_empty() {
            pos += 1;
            continue;
        }

        // Check for keywords (case-insensitive)
        let upper = word.to_uppercase();
        if upper == "AND" {
            tokens.push(Token {
                kind: TokenKind::And,
                text: word,
                pos: start,
            });
        } else if upper == "OR" {
            tokens.push(Token {
                kind: TokenKind::Or,
                text: word,
                pos: start,
            });
        } else if upper == "NOT" {
            tokens.push(Token {
                kind: TokenKind::Not,
                text: word,
                pos: start,
            });
        }
        // Check for field:value (word:word)
        else if let Some((field, _value)) = word.split_once(':')
            && word.matches(':').count() == 1
            && !field.is_empty()
        {
            tokens.push(Token {
                kind: TokenKind::FieldValue,
                text: word,
                pos: start,
            });
        } else {
            tokens.push(Token {
                kind: TokenKind::Term,
                text: word,
                pos: start,
            });
        }
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        text: String::new(),
        pos: len,
    });
    Ok(tokens)
}

/// Try to match a structural operator prefix at the start of `input`.
///
/// Returns `Some((kind, value, advance_bytes))` when recognized, or
/// `None` when the input does not start with a structural operator.
fn try_structural_op(input: &str) -> Option<(TokenKind, String, usize)> {
    // section:"Title" or section:Title
    if let Some(rest) = input.strip_prefix("section:") {
        return Some(parse_structural_value(TokenKind::Section, rest));
    }
    // heading:"Title" or heading:Title (alias for section)
    if let Some(rest) = input.strip_prefix("heading:") {
        return Some(parse_structural_value(TokenKind::Section, rest));
    }
    // links:[[target]] or links:"target" or links:target
    if let Some(rest) = input.strip_prefix("links:") {
        let rest_bytes = rest.as_bytes();
        if rest_bytes.first() == Some(&b'[') && rest_bytes.get(1) == Some(&b'[') {
            // links:[[target]]
            if let Some(close) = rest.find("]]") {
                let target = &rest[2..close];
                return Some((
                    TokenKind::Links,
                    target.to_string(),
                    "links:".len() + close + 2,
                ));
            }
        } else if rest_bytes.first() == Some(&b'"') {
            // links:"target"
            if let Some(close) = rest[1..].find('"') {
                let target = &rest[1..=close];
                return Some((
                    TokenKind::Links,
                    target.to_string(),
                    "links:".len() + close + 2,
                ));
            }
        } else {
            // links:target (bare word)
            let target = rest.split_ascii_whitespace().next().unwrap_or(rest);
            return Some((
                TokenKind::Links,
                target.to_string(),
                "links:".len() + target.len(),
            ));
        }
    }
    // code:lang or codeblock:lang
    if let Some(rest) = input.strip_prefix("code:") {
        let lang = rest.split_ascii_whitespace().next().unwrap_or(rest);
        return Some((
            TokenKind::Code,
            lang.to_string(),
            "code:".len() + lang.len(),
        ));
    }
    if let Some(rest) = input.strip_prefix("codeblock:") {
        let lang = rest.split_ascii_whitespace().next().unwrap_or(rest);
        return Some((
            TokenKind::Code,
            lang.to_string(),
            "codeblock:".len() + lang.len(),
        ));
    }

    None
}

/// Parse the value part of a structural operator (`section:`, `heading:`).
fn parse_structural_value(kind: TokenKind, rest: &str) -> (TokenKind, String, usize) {
    let prefix_len = if kind == TokenKind::Section {
        "section:".len()
    } else {
        "heading:".len()
    };
    let rest_bytes = rest.as_bytes();
    if rest_bytes.first() == Some(&b'"') {
        // quoted value
        if let Some(close) = rest[1..].find('"') {
            let value = &rest[1..=close];
            return (kind, value.to_string(), prefix_len + close + 2);
        }
        // unclosed quote — consume the rest
        (kind, rest[1..].to_string(), prefix_len + rest.len())
    } else {
        // bare word
        let value = rest.split_ascii_whitespace().next().unwrap_or(rest);
        (kind, value.to_string(), prefix_len + value.len())
    }
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

struct ParserState {
    tokens: Vec<Token>,
    pos: usize,
}

impl ParserState {
    fn peek(&self) -> TokenKind {
        self.tokens.get(self.pos).map_or(TokenKind::Eof, |t| t.kind)
    }

    fn advance(&mut self) -> &Token {
        let token = &self.tokens[self.pos];
        self.pos += 1;
        token
    }

    fn error(&self, message: &str) -> QueryError {
        let pos = self.tokens.get(self.pos).map_or(0, |t| t.pos);
        QueryError::Syntax {
            pos,
            message: message.to_string(),
        }
    }
}

/// Parse a DSL query string into an AST.
///
/// An empty input produces [`QueryExpr::All`].
///
/// # Errors
///
/// [`QueryError::Syntax`] on malformed input.
pub fn parse_query(input: &str) -> Result<QueryExpr, QueryError> {
    if input.trim().is_empty() {
        return Ok(QueryExpr::All);
    }
    let tokens = tokenize(input)?;
    let mut state = ParserState { tokens, pos: 0 };
    let expr = parse_or_expr(&mut state)?;
    // Ensure we consumed everything (trailing garbage is an error).
    if state.peek() != TokenKind::Eof {
        return Err(state.error("unexpected token after expression"));
    }
    Ok(expr)
}

/// `or_expr := and_expr ("OR" and_expr)*`
fn parse_or_expr(state: &mut ParserState) -> Result<QueryExpr, QueryError> {
    let mut left = parse_and_expr(state)?;
    while state.peek() == TokenKind::Or {
        state.advance(); // consume OR
        let right = parse_and_expr(state)?;
        // Flatten nested ORs
        match &mut left {
            QueryExpr::Or(terms) => {
                terms.push(right);
            }
            _ => {
                left = QueryExpr::Or(vec![left, right]);
            }
        }
    }
    Ok(left)
}

/// `and_expr := not_expr (not_expr)*`  (implicit AND via space,
/// plus explicit `AND` keyword which is treated as space)
fn parse_and_expr(state: &mut ParserState) -> Result<QueryExpr, QueryError> {
    let mut left = parse_not_expr(state)?;
    loop {
        // Skip explicit AND keywords — they are equivalent to space.
        while state.peek() == TokenKind::And {
            state.advance();
        }
        // Collect implicit AND terms while the next token is an atom start.
        if !is_atom_start(state.peek()) {
            break;
        }
        let right = parse_not_expr(state)?;
        match &mut left {
            QueryExpr::And(terms) => {
                terms.push(right);
            }
            _ => {
                left = QueryExpr::And(vec![left, right]);
            }
        }
    }
    Ok(left)
}

/// `not_expr := "NOT"? atom | "-" atom`
fn parse_not_expr(state: &mut ParserState) -> Result<QueryExpr, QueryError> {
    let negated = state.peek() == TokenKind::Not;
    if negated {
        state.advance(); // consume NOT / -
    }
    let mut expr = parse_atom(state)?;
    if negated {
        expr = QueryExpr::Not(Box::new(expr));
    }
    Ok(expr)
}

/// `atom := "(" or_expr ")" | field_expr | phrase | term`
fn parse_atom(state: &mut ParserState) -> Result<QueryExpr, QueryError> {
    match state.peek() {
        TokenKind::LParen => {
            state.advance(); // consume (
            let expr = parse_or_expr(state)?;
            if state.peek() != TokenKind::RParen {
                return Err(state.error("expected closing parenthesis"));
            }
            state.advance(); // consume )
            Ok(expr)
        }
        TokenKind::FieldValue => {
            let token = state.advance().clone();
            // The tokenizer only emits FieldValue for `<word>:` followed
            // by a value, so the separator is present by construction; a
            // missing one is a lexer bug and surfaces as a syntax error
            // at the token position.
            let Some((field, value)) = token.text.split_once(':') else {
                return Err(state.error("field token missing ':' separator"));
            };
            Ok(QueryExpr::Field {
                field: field.to_string(),
                value: value.to_string(),
            })
        }
        TokenKind::Section => {
            let token = state.advance().clone();
            // Determine the field name from the original text position.
            // Both `section:` and `heading:` map to the same internal
            // field but preserve their user-facing name for explain output.
            Ok(QueryExpr::Field {
                field: "section".to_string(),
                value: token.text,
            })
        }
        TokenKind::Links => {
            let token = state.advance().clone();
            Ok(QueryExpr::Field {
                field: "links".to_string(),
                value: token.text,
            })
        }
        TokenKind::Code => {
            let token = state.advance().clone();
            Ok(QueryExpr::Field {
                field: "code".to_string(),
                value: token.text,
            })
        }
        TokenKind::Phrase => {
            let token = state.advance().clone();
            Ok(QueryExpr::Phrase(token.text))
        }
        TokenKind::Term => {
            let token = state.advance().clone();
            Ok(QueryExpr::Term(token.text))
        }
        TokenKind::Eof => Err(state.error("unexpected end of input")),
        other => Err(state.error(&format!("unexpected token: {other:?}"))),
    }
}

/// Whether `kind` can start an atom (for implicit AND detection).
const fn is_atom_start(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Term
            | TokenKind::Phrase
            | TokenKind::FieldValue
            | TokenKind::Section
            | TokenKind::Links
            | TokenKind::Code
            | TokenKind::Not
            | TokenKind::LParen
    )
}

// ---------------------------------------------------------------------------
// Field mapping
// ---------------------------------------------------------------------------

/// Map a parsed field name to the corresponding tantivy schema field.
///
/// Returns the [`Field`] handle and whether the value should be compiled
/// through the `QueryParser` (for full-text fields like `title:` and
/// `body:`) or as a term query (for STRING fields like `type:`).
struct FieldMapping {
    /// The primary tantivy field handle.
    field: Field,
    /// An optional second field (for `type:` which maps to both
    /// `doc_type` and `issue_type`).
    second_field: Option<Field>,
    /// Whether to use the `QueryParser` instead of a `TermQuery` (for
    /// tokenized TEXT fields).
    use_query_parser: bool,
    /// Whether the field is multi-valued in the index (the
    /// structure fields hold one term per value). Comma-separated query
    /// values expand to an OR over the parts; single values compile to
    /// a plain member-matching `TermQuery`.
    comma_or: bool,
}

/// The query-DSL field spellings, one row per mapping arm — the data
/// form of the `field:value` grammar's accepted names (the canonical
/// spelling first, then its aliases).
///
/// The mapping resolves a parsed name through this table, and the
/// guide gates read it as the vocabulary the query-DSL reference page
/// must carry. `type` and `doc_type` stay separate arms: `type` matches
/// docs and issues (OR), `doc_type` matches docs only.
pub const DSL_FIELD_ALIASES: &[(&str, &[&str])] = &[
    ("type", &[]),
    ("doc_type", &[]),
    ("status", &[]),
    ("tags", &["tag", "label", "labels"]),
    ("path", &["file"]),
    ("title", &[]),
    ("body", &["content"]),
    ("heading", &["section"]),
    ("links", &["link"]),
    ("code", &["codeblock", "lang", "language"]),
    ("id", &[]),
    ("priority", &[]),
];

/// The canonical field name for a parsed spelling, resolved through
/// [`DSL_FIELD_ALIASES`].
fn canonical_field_name(field_name: &str) -> Option<&'static str> {
    DSL_FIELD_ALIASES
        .iter()
        .find(|(name, aliases)| *name == field_name || aliases.contains(&field_name))
        .map(|(name, _)| *name)
}

fn map_field(field_name: &str, fields: &IndexFields) -> Option<FieldMapping> {
    match canonical_field_name(field_name)? {
        "type" => Some(FieldMapping {
            field: fields.doc_type,
            second_field: Some(fields.issue_type),
            use_query_parser: false,
            comma_or: false,
        }),
        "doc_type" => Some(FieldMapping {
            field: fields.doc_type,
            second_field: None,
            use_query_parser: false,
            comma_or: false,
        }),
        "status" => Some(FieldMapping {
            field: fields.status,
            second_field: None,
            use_query_parser: false,
            comma_or: false,
        }),
        "tags" => Some(FieldMapping {
            field: fields.tags,
            second_field: None,
            use_query_parser: false,
            comma_or: false,
        }),
        "path" => Some(FieldMapping {
            field: fields.path,
            second_field: None,
            use_query_parser: false,
            comma_or: false,
        }),
        "title" => Some(FieldMapping {
            field: fields.title,
            second_field: None,
            use_query_parser: true,
            comma_or: false,
        }),
        "body" => Some(FieldMapping {
            field: fields.body,
            second_field: None,
            use_query_parser: true,
            comma_or: false,
        }),
        // Per-heading member match — a doc matches when any one of its
        // headings equals the term.
        "heading" => Some(FieldMapping {
            field: fields.headings,
            second_field: None,
            use_query_parser: false,
            comma_or: true,
        }),
        // Per-target member match (a doc linking to several
        // targets is found by any one of them).
        "links" => Some(FieldMapping {
            field: fields.link_targets,
            second_field: None,
            use_query_parser: false,
            comma_or: true,
        }),
        // Per-language member match (a doc with several code
        // blocks is found by any one of their languages).
        "code" => Some(FieldMapping {
            field: fields.codeblock_langs,
            second_field: None,
            use_query_parser: false,
            comma_or: true,
        }),
        "id" => Some(FieldMapping {
            field: fields.id,
            second_field: None,
            use_query_parser: false,
            comma_or: false,
        }),
        // The named priority value, exact-term (the declared ordinal
        // carries the rank — see `compile_declared_field`).
        "priority" => Some(FieldMapping {
            field: fields.priority,
            second_field: None,
            use_query_parser: false,
            comma_or: false,
        }),
        // Unknown fields — caller must handle (see compile_field).
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// AST → tantivy Query compiler
// ---------------------------------------------------------------------------

/// Compile a parsed query AST into a tantivy [`Query`].
///
/// # Errors
///
/// [`QueryError::InvalidQuery`] when the tantivy `QueryParser` rejects the
/// full-text portion.
pub fn compile_query(
    expr: &QueryExpr,
    index: &tantivy::Index,
    fields: &IndexFields,
) -> Result<Box<dyn Query>, QueryError> {
    match expr {
        QueryExpr::All => Ok(Box::new(AllQuery)),
        QueryExpr::Term(term) => {
            let parser = QueryParser::for_index(index, vec![fields.body, fields.title]);
            Ok(parser.parse_query(term)?)
        }
        QueryExpr::Phrase(phrase) => {
            let parser = QueryParser::for_index(index, vec![fields.body, fields.title]);
            let quoted = format!("\"{phrase}\"");
            Ok(parser.parse_query(&quoted)?)
        }
        QueryExpr::Field { field, value } => compile_field(field, value, index, fields),
        QueryExpr::And(terms) => {
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            let mut has_positive = false;
            for term in terms {
                if let QueryExpr::Not(inner) = term {
                    // A NOT child becomes a direct MustNot clause of this
                    // conjunction. Wrapping it in a nested
                    // Must would embed a MustNot-only BooleanQuery, which
                    // matches nothing — dragging the whole AND down.
                    clauses.push((Occur::MustNot, compile_query(inner, index, fields)?));
                } else {
                    has_positive = true;
                    clauses.push((Occur::Must, compile_query(term, index, fields)?));
                }
            }
            if !has_positive {
                // All-negative conjunction: tantivy matches
                // nothing when every clause is MustNot — anchor on
                // match-all so the negatives read as a complement.
                clauses.insert(0, (Occur::Must, Box::new(AllQuery)));
            }
            Ok(Box::new(BooleanQuery::new(clauses)))
        }
        QueryExpr::Or(terms) => {
            let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            for term in terms {
                clauses.push((Occur::Should, compile_query(term, index, fields)?));
            }
            Ok(Box::new(BooleanQuery::new(clauses)))
        }
        QueryExpr::Not(term) => {
            let inner = compile_query(term, index, fields)?;
            // A bare negation is match-all minus the inner query
            // A BooleanQuery with only a MustNot clause
            // matches nothing in tantivy — it needs a positive anchor.
            Ok(Box::new(BooleanQuery::new(vec![
                (Occur::Must, Box::new(AllQuery)),
                (Occur::MustNot, inner),
            ])))
        }
    }
}

/// Compile a `field:value` expression.
/// Strip ONE surrounding double-quote pair from a field value:
/// the tokenizer keeps quotes on quoted values so the
/// phrase survives the word scan; exact-term compilation matches the
/// value's text, never its quote marks. An unpaired quote leaves the
/// remaining text (the tokenizer errors on unclosed quotes before this
/// runs, so the unpaired arm is defensive only).
fn strip_surrounding_quotes(value: &str) -> &str {
    let Some(inner) = value.strip_prefix('"') else {
        return value;
    };
    inner.strip_suffix('"').unwrap_or(inner)
}

/// Compile a declared enum field: resolve the query value to its rank
/// (declaration order, first = highest) and match the ordinal the index
/// stores. A value outside the declared set is a loud error naming the
/// set — an unranked value can never match.
fn compile_declared_field(
    field_name: &str,
    value: &str,
    declared: &crate::index::DeclaredField,
) -> Result<Box<dyn Query>, QueryError> {
    let exact_value = strip_surrounding_quotes(value);
    let rank = declared
        .rank(exact_value)
        .ok_or_else(|| QueryError::Syntax {
            pos: 0,
            message: format!(
                "invalid value for field '{field_name}': expected one of {}, got '{value}'",
                declared.values.join(", ")
            ),
        })?;
    Ok(Box::new(TermQuery::new(
        Term::from_field_u64(declared.ordinal, rank),
        IndexRecordOption::Basic,
    )))
}

/// Compile a state-predicate field: the standard's six booleans derive
/// read-only from `status`, so `predicate:true` is the union of the
/// statuses whose derivation carries the predicate, and
/// `predicate:false` its complement (a document without a status term is
/// likewise not carrying the predicate). `verified` has no nask
/// counterpart, so its true branch matches nothing.
fn compile_state_predicate(
    field_name: &str,
    predicate: crate::oslc::StatePredicate,
    value: &str,
    fields: &IndexFields,
) -> Result<Box<dyn Query>, QueryError> {
    let exact_value = strip_surrounding_quotes(value);
    let positive = match exact_value {
        "true" => true,
        "false" => false,
        other => {
            return Err(QueryError::Syntax {
                pos: 0,
                message: format!(
                    "invalid value for field '{field_name}': expected true or false, got \
                     '{other}'"
                ),
            });
        }
    };
    let matching: Vec<Box<dyn Query>> = crate::issue::ALL_STATUSES
        .iter()
        .copied()
        .filter(|status| predicate.holds(*status))
        .map(|status| {
            Box::new(TermQuery::new(
                Term::from_field_text(fields.status, &status.to_string()),
                IndexRecordOption::Basic,
            )) as Box<dyn Query>
        })
        .collect();
    if positive {
        if matching.is_empty() {
            // The never-matching query (tantivy matches nothing without a
            // positive clause): all minus all.
            return Ok(Box::new(BooleanQuery::new(vec![
                (Occur::Must, Box::new(AllQuery)),
                (Occur::MustNot, Box::new(AllQuery)),
            ])));
        }
        return Ok(Box::new(BooleanQuery::new(
            matching
                .into_iter()
                .map(|query| (Occur::Should, query))
                .collect(),
        )));
    }
    if matching.is_empty() {
        // The complement of nothing: everything.
        return Ok(Box::new(AllQuery));
    }
    // Match-all minus the union (the anchored negation shape).
    Ok(Box::new(BooleanQuery::new(vec![
        (Occur::Must, Box::new(AllQuery)),
        (
            Occur::MustNot,
            Box::new(BooleanQuery::new(
                matching
                    .into_iter()
                    .map(|query| (Occur::Should, query))
                    .collect(),
            )),
        ),
    ])))
}

fn compile_field(
    field_name: &str,
    value: &str,
    index: &tantivy::Index,
    fields: &IndexFields,
) -> Result<Box<dyn Query>, QueryError> {
    // The six standard state predicates derive read-only from `status`
    // (never stored), so the field compiles to the status terms its
    // derivation carries.
    if let Some(predicate) = crate::oslc::StatePredicate::from_wire(field_name) {
        return compile_state_predicate(field_name, predicate, value, fields);
    }
    // A declared enum field resolves the query value to its rank
    // (declaration order, first = highest) and matches the ordinal the
    // index stores.
    if let Some(declared) = fields.declared.get(field_name) {
        return compile_declared_field(field_name, value, declared);
    }
    if let Some(mapping) = map_field(field_name, fields) {
        // A quoted value keeps its quotes through the
        // tokenizer. Query-parser fields re-drive tantivy's phrase
        // parsing with them (a field-scoped phrase); exact-term fields
        // strip the surrounding pair first — the term is the value's
        // text, never its quote marks.
        let exact_value = strip_surrounding_quotes(value);
        if mapping.use_query_parser {
            // Full-text field: use QueryParser for stemming/tokenization
            let parser = QueryParser::for_index(index, vec![mapping.field]);
            Ok(parser.parse_query(value)?)
        } else if let Some(second_field) = mapping.second_field {
            // `type:` maps to BOTH doc_type and issue_type (OR) so
            // `type:bug` finds issues with issue_type=bug and docs with
            // doc_type=bug.
            let term1 = TermQuery::new(
                Term::from_field_text(mapping.field, exact_value),
                IndexRecordOption::Basic,
            );
            let term2 = TermQuery::new(
                Term::from_field_text(second_field, exact_value),
                IndexRecordOption::Basic,
            );
            Ok(Box::new(BooleanQuery::new(vec![
                (Occur::Should, Box::new(term1)),
                (Occur::Should, Box::new(term2)),
            ])))
        } else {
            // STRING field: exact term query — except on the multi-valued
            // structure fields, where comma-separated values
            // expand to an OR over the parts (`code:rust,python` matches
            // a document indexed with either language). A single value —
            // or a single non-empty part after trimming — compiles to the
            // plain `TermQuery`, which on a multi-valued field matches
            // when ANY stored value equals the term (member match).
            let parts: Vec<&str> = if mapping.comma_or {
                exact_value
                    .split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .collect()
            } else {
                vec![exact_value]
            };
            if parts.len() <= 1 {
                // Single (or literal-comma) value: plain exact term. An
                // all-comma value like `code:,` keeps the raw value — it
                // matches nothing, exactly as before.
                let part = parts.first().copied().unwrap_or(exact_value);
                Ok(Box::new(TermQuery::new(
                    Term::from_field_text(mapping.field, part),
                    IndexRecordOption::Basic,
                )))
            } else {
                let clauses = parts
                    .iter()
                    .map(|part| {
                        (
                            Occur::Should,
                            Box::new(TermQuery::new(
                                Term::from_field_text(mapping.field, part),
                                IndexRecordOption::Basic,
                            )) as Box<dyn Query>,
                        )
                    })
                    .collect();
                Ok(Box::new(BooleanQuery::new(clauses)))
            }
        }
    } else {
        // Unknown field: loud error listing valid fields.
        // The declared enum fields join the list, so a caller can recover
        // without a discovery call.
        let mut valid: Vec<&str> = vec![
            "type",
            "doc_type",
            "status",
            "tags",
            "tag",
            "label",
            "labels",
            "path",
            "file",
            "title",
            "body",
            "content",
            "heading",
            "section",
            "links",
            "link",
            "code",
            "codeblock",
            "lang",
            "language",
            "id",
            "priority",
            "closed",
            "inProgress",
            "fixed",
            "reviewed",
            "verified",
            "approved",
        ];
        valid.extend(fields.declared.keys().map(String::as_str));
        Err(QueryError::Syntax {
            pos: 0,
            message: format!(
                "unknown field '{field_name}'; valid fields: {}",
                valid.join(", ")
            ),
        })
    }
}

// ---------------------------------------------------------------------------
// Explain (debug output)
// ---------------------------------------------------------------------------

/// Parse a DSL string and return a human-readable explanation of the
/// parsed structure and the compiled tantivy query.
///
/// # Errors
///
/// [`QueryError::Syntax`] when the input is malformed.
pub fn explain_query(input: &str) -> Result<String, QueryError> {
    let expr = parse_query(input)?;
    let mut out = String::new();
    fmt_expr(&expr, 0, &mut out);
    Ok(out)
}

/// Recursively format an AST node with indentation.
fn fmt_expr(expr: &QueryExpr, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match expr {
        QueryExpr::All => {
            let _ = writeln!(out, "{pad}All (match everything)");
        }
        QueryExpr::Term(term) => {
            let _ = writeln!(out, "{pad}Term: \"{term}\" → QueryParser(body, title)");
        }
        QueryExpr::Phrase(phrase) => {
            let _ = writeln!(out, "{pad}Phrase: \"{phrase}\" → QueryParser(body, title)");
        }
        QueryExpr::Field { field, value } => {
            let _ = writeln!(out, "{pad}Field: {field}:{value} → TermQuery");
        }
        QueryExpr::And(terms) => {
            let _ = writeln!(out, "{pad}AND ({} clauses):", terms.len());
            for term in terms {
                fmt_expr(term, indent + 1, out);
            }
        }
        QueryExpr::Or(terms) => {
            let _ = writeln!(out, "{pad}OR ({} clauses):", terms.len());
            for term in terms {
                fmt_expr(term, indent + 1, out);
            }
        }
        QueryExpr::Not(term) => {
            let _ = writeln!(out, "{pad}NOT:");
            fmt_expr(term, indent + 1, out);
        }
    }
}
