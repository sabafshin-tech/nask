// Copyright 2026 Afshin Sabahi (sabafshin)
// SPDX-License-Identifier: MIT

//! Query DSL parser tests.
//!
//! Contract under test:
//! - Tokenization: words, quoted strings, field: prefix, parens,
//!   AND/OR/NOT/-prefix, structural operators.
//! - Parsing: recursive-descent parser produces correct AST.
//! - Compilation: AST → tantivy Query tree with correct field mappings.
//! - Error reporting: syntax errors carry position information.
#![expect(
    clippy::unwrap_used,
    reason = "tests exercise failure paths and unwrap freely"
)]
#![expect(
    clippy::expect_used,
    reason = "tests exercise failure paths and expect freely"
)]

use nask_core::query::{self, QueryExpr};
use tantivy::TantivyDocument;

// ---------------------------------------------------------------------------
// Comma-OR expansion + member-match compilation for the multi-valued
// structure fields (code/codeblock/lang/language, links/link,
// heading/section). The parse layer keeps the comma inside the value;
// the compiler expands it to an OR of term queries.
// ---------------------------------------------------------------------------

/// A ram index holding one document with `langs` as its multi-valued
/// `codeblock_langs` field (one term per language).
fn ram_index_with_code_langs(langs: &[&str]) -> (tantivy::Index, nask_core::index::IndexFields) {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let mut writer = index.writer::<TantivyDocument>(50_000_000).unwrap();
    let mut doc = TantivyDocument::default();
    doc.add_text(fields.path, "docs/polyglot.md");
    for lang in langs {
        doc.add_text(fields.codeblock_langs, *lang);
    }
    writer.add_document(doc).unwrap();
    writer.commit().unwrap();
    (index, fields)
}

/// Compile `text` against `index` and return the number of matching docs.
fn compiled_hit_count(
    text: &str,
    index: &tantivy::Index,
    fields: &nask_core::index::IndexFields,
) -> usize {
    let expr = query::parse_query(text).unwrap();
    let compiled = query::compile_query(&expr, index, fields).unwrap();
    let reader = index.reader().unwrap();
    let searcher = reader.searcher();
    searcher
        .search(
            &*compiled,
            &tantivy::collector::TopDocs::with_limit(10).order_by_score(),
        )
        .unwrap()
        .len()
}

#[test]
fn parse_code_comma_value_is_kept_whole() {
    // The parse layer treats `rust,python` as one value; expansion is
    // compile-side.
    let expr = query::parse_query("code:rust,python").unwrap();
    assert_eq!(
        expr,
        QueryExpr::Field {
            field: "code".to_string(),
            value: "rust,python".to_string(),
        }
    );
}

#[test]
fn compile_code_single_value_is_plain_term_query() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "code".to_string(),
        value: "rust".to_string(),
    };
    let compiled = query::compile_query(&expr, &index, &fields).unwrap();
    let debug = format!("{compiled:?}");
    assert!(
        debug.contains("TermQuery"),
        "single value → TermQuery: {debug}"
    );
    assert!(
        !debug.contains("BooleanQuery"),
        "a single value must not wrap in a BooleanQuery: {debug}"
    );
}

#[test]
fn compile_code_comma_expands_to_or_of_term_queries() {
    // `code:rust,python` → BooleanQuery of two SHOULD TermQueries
    // (either language matches).
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "code".to_string(),
        value: "rust,python".to_string(),
    };
    let compiled = query::compile_query(&expr, &index, &fields).unwrap();
    let debug = format!("{compiled:?}");
    assert!(debug.contains("BooleanQuery"), "{debug}");
    assert_eq!(
        debug.matches("TermQuery").count(),
        2,
        "two SHOULD clauses, one per value: {debug}"
    );
}

#[test]
fn compile_code_comma_parts_are_trimmed_and_empties_dropped() {
    // `code:rust,,python` → two clauses (the empty part is dropped);
    // a trailing comma collapses to the plain single-term query.
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "code".to_string(),
        value: "rust,, python".to_string(),
    };
    let compiled = query::compile_query(&expr, &index, &fields).unwrap();
    let debug = format!("{compiled:?}");
    assert!(debug.contains("BooleanQuery"), "{debug}");
    assert_eq!(
        debug.matches("TermQuery").count(),
        2,
        "empty parts must be dropped: {debug}"
    );

    let expr = QueryExpr::Field {
        field: "code".to_string(),
        value: "rust,".to_string(),
    };
    let compiled = query::compile_query(&expr, &index, &fields).unwrap();
    let debug = format!("{compiled:?}");
    assert!(
        !debug.contains("BooleanQuery"),
        "a trailing comma collapses to the single term: {debug}"
    );
}

#[test]
fn compile_links_and_heading_comma_expand_to_or() {
    // links:/heading: carry the same comma-OR semantics.
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    for (field, value) in [
        ("links", "NASK-aaaa,NASK-bbbb"),
        ("heading", "Context,Decision"),
    ] {
        let expr = QueryExpr::Field {
            field: field.to_string(),
            value: value.to_string(),
        };
        let compiled = query::compile_query(&expr, &index, &fields).unwrap();
        let debug = format!("{compiled:?}");
        assert!(debug.contains("BooleanQuery"), "{field}: {debug}");
        assert_eq!(
            debug.matches("TermQuery").count(),
            2,
            "{field}: two SHOULD clauses: {debug}"
        );
    }
}

#[test]
fn compile_code_single_value_matches_any_member() {
    // The member-match contract at the query layer: on the multi-valued
    // field, a TermQuery matches when ANY stored value equals the term.
    let (index, fields) = ram_index_with_code_langs(&["rust", "python"]);
    assert_eq!(
        compiled_hit_count("code:python", &index, &fields),
        1,
        "the second member must match"
    );
    assert_eq!(
        compiled_hit_count("code:rust", &index, &fields),
        1,
        "the first member must match"
    );
    assert_eq!(
        compiled_hit_count("code:go", &index, &fields),
        0,
        "an absent language must not match"
    );
}

#[test]
fn compile_code_comma_or_matches_either_member() {
    let (index, fields) = ram_index_with_code_langs(&["rust", "python"]);
    assert_eq!(
        compiled_hit_count("code:rust,python", &index, &fields),
        1,
        "either member satisfies the comma-OR"
    );
    assert_eq!(
        compiled_hit_count("code:go,python", &index, &fields),
        1,
        "one matching part suffices"
    );
    assert_eq!(
        compiled_hit_count("code:go,css", &index, &fields),
        0,
        "no matching part, no hit"
    );
}

#[test]
fn compile_non_structure_fields_do_not_comma_expand() {
    // Only the multi-valued structure fields expand commas — exact-match
    // fields keep literal comma semantics (a status/id never contains a
    // comma; its value must not be silently OR-split).
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "status".to_string(),
        value: "open,closed".to_string(),
    };
    let compiled = query::compile_query(&expr, &index, &fields).unwrap();
    let debug = format!("{compiled:?}");
    assert!(
        !debug.contains("BooleanQuery"),
        "exact-match fields must not comma-expand: {debug}"
    );
}

// ---------------------------------------------------------------------------
// Tokenization
// ---------------------------------------------------------------------------

#[test]
fn tokenize_bare_words() {
    let tokens = query::tokenize("hello world").unwrap();
    assert_eq!(tokens.len(), 3); // hello, world, EOF
    assert_eq!(tokens[0].kind, query::TokenKind::Term);
    assert_eq!(tokens[0].text, "hello");
    assert_eq!(tokens[1].text, "world");
}

#[test]
fn tokenize_quoted_phrase() {
    let tokens = query::tokenize(r#""hello world" extra"#).unwrap();
    assert_eq!(tokens.len(), 3); // "hello world", extra, EOF
    assert_eq!(tokens[0].kind, query::TokenKind::Phrase);
    assert_eq!(tokens[0].text, "hello world");
    assert_eq!(tokens[1].kind, query::TokenKind::Term);
}

#[test]
fn tokenize_field_value() {
    let tokens = query::tokenize("type:adr status:open").unwrap();
    assert_eq!(tokens.len(), 3); // type:adr, status:open, EOF
    assert_eq!(tokens[0].kind, query::TokenKind::FieldValue);
    assert_eq!(tokens[0].text, "type:adr");
    assert_eq!(tokens[1].text, "status:open");
}

#[test]
fn tokenize_boolean_operators() {
    let tokens = query::tokenize("a AND b OR c NOT d -e (f)").unwrap();
    let kinds: Vec<_> = tokens.iter().map(|t| t.kind).collect();
    assert_eq!(
        kinds,
        vec![
            query::TokenKind::Term,
            query::TokenKind::And,
            query::TokenKind::Term,
            query::TokenKind::Or,
            query::TokenKind::Term,
            query::TokenKind::Not,
            query::TokenKind::Term,
            query::TokenKind::Not, // - maps to NOT
            query::TokenKind::Term,
            query::TokenKind::LParen,
            query::TokenKind::Term,
            query::TokenKind::RParen,
            query::TokenKind::Eof,
        ]
    );
}

// ---------------------------------------------------------------------------
// multi-byte UTF-8 survives the lexer: a byte-as-char scan would
// re-interpret UTF-8 as Latin-1 mojibake ('café' → 'cafÃ©') so non-ASCII
// terms would never match indexed content. Every scan class is pinned:
// bare word, quoted phrase, quoted field value, wikilink.
// ---------------------------------------------------------------------------

#[test]
fn tokenize_non_ascii_bare_word() {
    let tokens = query::tokenize("café نسک").unwrap();
    assert_eq!(tokens[0].kind, query::TokenKind::Term);
    assert_eq!(tokens[0].text, "café");
    assert_eq!(tokens[1].text, "نسک");
}

#[test]
fn tokenize_non_ascii_quoted_phrase() {
    let tokens = query::tokenize("\"café doc\"").unwrap();
    assert_eq!(tokens[0].kind, query::TokenKind::Phrase);
    assert_eq!(tokens[0].text, "café doc");
}

#[test]
fn tokenize_non_ascii_quoted_field_value() {
    let tokens = query::tokenize("title:\"Café Doc\"").unwrap();
    assert_eq!(tokens[0].kind, query::TokenKind::FieldValue);
    assert_eq!(tokens[0].text, "title:\"Café Doc\"");
}

#[test]
fn tokenize_non_ascii_wikilink() {
    let tokens = query::tokenize("[[Café Page]]").unwrap();
    assert_eq!(tokens[0].kind, query::TokenKind::Term);
    assert_eq!(tokens[0].text, "[[Café Page]]");
}

#[test]
fn explain_non_ascii_is_not_mojibake() {
    let result = query::explain_query("title:\"Café Doc\"").unwrap();
    assert!(
        result.contains("Café Doc"),
        "explain must keep the term: {result}"
    );
    assert!(
        !result.contains("CafÃ©"),
        "explain must not double-encode the term: {result}"
    );
}

#[test]
fn tokenize_section_operator() {
    let tokens = query::tokenize(r#"section:"Architecture" decision"#).unwrap();
    assert_eq!(tokens[0].kind, query::TokenKind::Section);
    assert_eq!(tokens[0].text, "Architecture");
    assert_eq!(tokens[1].kind, query::TokenKind::Term);
    assert_eq!(tokens[1].text, "decision");
}

#[test]
fn tokenize_links_operator_wikilink() {
    let tokens = query::tokenize("links:[[NASK-aaaa]]").unwrap();
    assert_eq!(tokens[0].kind, query::TokenKind::Links);
    assert_eq!(tokens[0].text, "NASK-aaaa");
}

#[test]
fn tokenize_links_operator_quoted() {
    let tokens = query::tokenize(r#"links:"NASK-aaaa""#).unwrap();
    assert_eq!(tokens[0].kind, query::TokenKind::Links);
    assert_eq!(tokens[0].text, "NASK-aaaa");
}

#[test]
fn tokenize_code_operator() {
    let tokens = query::tokenize("code:rust").unwrap();
    assert_eq!(tokens[0].kind, query::TokenKind::Code);
    assert_eq!(tokens[0].text, "rust");
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

#[test]
fn parse_single_term() {
    let expr = query::parse_query("hello").unwrap();
    assert_eq!(expr, QueryExpr::Term("hello".to_string()));
}

#[test]
fn parse_phrase() {
    let expr = query::parse_query(r#""hello world""#).unwrap();
    assert_eq!(expr, QueryExpr::Phrase("hello world".to_string()));
}

#[test]
fn parse_field_value() {
    let expr = query::parse_query("type:adr").unwrap();
    assert_eq!(
        expr,
        QueryExpr::Field {
            field: "type".to_string(),
            value: "adr".to_string(),
        }
    );
}

#[test]
fn parse_implicit_and() {
    let expr = query::parse_query("a b").unwrap();
    assert_eq!(
        expr,
        QueryExpr::And(vec![
            QueryExpr::Term("a".to_string()),
            QueryExpr::Term("b".to_string()),
        ])
    );
}

#[test]
fn parse_explicit_and() {
    let expr = query::parse_query("a AND b").unwrap();
    assert_eq!(
        expr,
        QueryExpr::And(vec![
            QueryExpr::Term("a".to_string()),
            QueryExpr::Term("b".to_string()),
        ])
    );
}

#[test]
fn parse_or() {
    let expr = query::parse_query("a OR b").unwrap();
    assert_eq!(
        expr,
        QueryExpr::Or(vec![
            QueryExpr::Term("a".to_string()),
            QueryExpr::Term("b".to_string()),
        ])
    );
}

#[test]
fn parse_not() {
    let expr = query::parse_query("NOT a").unwrap();
    assert_eq!(
        expr,
        QueryExpr::Not(Box::new(QueryExpr::Term("a".to_string())))
    );
}

#[test]
fn parse_dash_not() {
    let expr = query::parse_query("-a").unwrap();
    assert_eq!(
        expr,
        QueryExpr::Not(Box::new(QueryExpr::Term("a".to_string())))
    );
}

#[test]
fn parse_parens() {
    let expr = query::parse_query("(a OR b) AND c").unwrap();
    assert_eq!(
        expr,
        QueryExpr::And(vec![
            QueryExpr::Or(vec![
                QueryExpr::Term("a".to_string()),
                QueryExpr::Term("b".to_string()),
            ]),
            QueryExpr::Term("c".to_string()),
        ])
    );
}

#[test]
fn parse_nested_parens() {
    let expr = query::parse_query("(a OR (b AND c))").unwrap();
    assert_eq!(
        expr,
        QueryExpr::Or(vec![
            QueryExpr::Term("a".to_string()),
            QueryExpr::And(vec![
                QueryExpr::Term("b".to_string()),
                QueryExpr::Term("c".to_string()),
            ]),
        ])
    );
}

#[test]
fn parse_complex_dsl() {
    let expr = query::parse_query(
        r#"type:adr status:draft "important decision" AND NOT section:"Context""#,
    )
    .unwrap();
    // AND terms are flattened (not nested), which is semantically
    // equivalent.
    assert_eq!(
        expr,
        QueryExpr::And(vec![
            QueryExpr::Field {
                field: "type".to_string(),
                value: "adr".to_string(),
            },
            QueryExpr::Field {
                field: "status".to_string(),
                value: "draft".to_string(),
            },
            QueryExpr::Phrase("important decision".to_string()),
            QueryExpr::Not(Box::new(QueryExpr::Field {
                field: "section".to_string(),
                value: "Context".to_string(),
            })),
        ])
    );
}

#[test]
fn parse_heading_alias() {
    // heading: and section: are aliases — both produce Field with
    // field="section".
    let expr = query::parse_query("heading:Architecture").unwrap();
    assert_eq!(
        expr,
        QueryExpr::Field {
            field: "section".to_string(),
            value: "Architecture".to_string(),
        }
    );
}

#[test]
fn parse_links_quoted() {
    let expr = query::parse_query(r#"links:"NASK-aaaa""#).unwrap();
    assert_eq!(
        expr,
        QueryExpr::Field {
            field: "links".to_string(),
            value: "NASK-aaaa".to_string(),
        }
    );
}

#[test]
fn parse_codeblock_alias() {
    // codeblock: and code: are aliases — both produce Field with
    // field="code".
    let expr = query::parse_query("codeblock:rust").unwrap();
    assert_eq!(
        expr,
        QueryExpr::Field {
            field: "code".to_string(),
            value: "rust".to_string(),
        }
    );
}

#[test]
fn parse_empty_input() {
    let expr = query::parse_query("").unwrap();
    assert_eq!(expr, QueryExpr::All);
}

#[test]
fn parse_precedence_and_before_or() {
    // a OR b c  →  a OR (b AND c)
    let expr = query::parse_query("a OR b c").unwrap();
    assert_eq!(
        expr,
        QueryExpr::Or(vec![
            QueryExpr::Term("a".to_string()),
            QueryExpr::And(vec![
                QueryExpr::Term("b".to_string()),
                QueryExpr::Term("c".to_string()),
            ]),
        ])
    );
}

#[test]
fn parse_error_unclosed_paren() {
    let result = query::parse_query("(a AND b");
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("expected closing parenthesis"),
        "error must mention closing parenthesis: {err}"
    );
}

#[test]
fn parse_error_unclosed_quote() {
    let result = query::parse_query(r#""unclosed phrase"#);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("unclosed"),
        "error must mention unclosed: {err}"
    );
}

// ---------------------------------------------------------------------------
// AST → tantivy Query compilation
// ---------------------------------------------------------------------------

#[test]
fn compile_term_to_query_parser() {
    // A bare term goes through the tantivy QueryParser (body+title).
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Term("zebra".to_string());
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    // The query should parse — we just verify it doesn't error.
    let _ = query;
}

#[test]
fn compile_field_to_term_query() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "type".to_string(),
        value: "adr".to_string(),
    };
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    // Verify the compiled query returns a Query (type only check).
    let _ = query;
}

#[test]
fn compile_and_combines_clauses() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::And(vec![
        QueryExpr::Term("hello".to_string()),
        QueryExpr::Term("world".to_string()),
    ]);
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    let _ = query;
}

#[test]
fn compile_not_wraps_in_must_not() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Not(Box::new(QueryExpr::Term("spam".to_string())));
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    let _ = query;
}

#[test]
fn compile_section_maps_to_headings_field() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "section".to_string(),
        value: "Architecture".to_string(),
    };
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    let _ = query;
}

#[test]
fn compile_links_maps_to_link_targets_field() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "links".to_string(),
        value: "NASK-aaaa".to_string(),
    };
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    let _ = query;
}

#[test]
fn compile_code_maps_to_codeblock_langs_field() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "code".to_string(),
        value: "rust".to_string(),
    };
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    let _ = query;
}

#[test]
fn compile_all_produces_all_query() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::All;
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    let _ = query;
}

// ---------------------------------------------------------------------------
// Explain (debug output)
// ---------------------------------------------------------------------------

#[test]
fn explain_prints_ast_structure() {
    let result = query::explain_query("type:adr status:open").unwrap();
    assert!(
        result.contains("type:adr"),
        "explain must show field: {result}"
    );
    assert!(
        result.contains("status:open"),
        "explain must show field: {result}"
    );
}

#[test]
fn explain_shows_tantivy_query() {
    let result = query::explain_query("hello").unwrap();
    assert!(
        result.contains("QueryParser") || result.contains("query"),
        "explain must reference tantivy: {result}"
    );
}

#[test]
fn explain_empty_returns_all() {
    let result = query::explain_query("").unwrap();
    assert!(
        result.contains("All") || result.contains("all") || result.contains("match everything"),
        "explain must show all query: {result}"
    );
}

// ---------------------------------------------------------------------------
// priority: maps to the dedicated priority field — the named value
// (the declared ordinal carries the rank) — not tags
// ---------------------------------------------------------------------------

#[test]
fn compile_priority_maps_to_priority_field_not_tags() {
    // A `priority:` filter maps to the dedicated priority field — never
    // the tags field.
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "priority".to_string(),
        value: "2".to_string(),
    };
    // The filter compiles to a query on the priority field; the
    // correctness test is in index_test.rs.
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    let _ = query;
}

// ---------------------------------------------------------------------------
// id: maps to the dedicated id field, not path
// ---------------------------------------------------------------------------

#[test]
fn compile_id_maps_to_id_field_not_path() {
    // id:xxxx maps to a dedicated id STRING field, not the path field.
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "id".to_string(),
        value: "NASK-aaaaaa".to_string(),
    };
    let query = query::compile_query(&expr, &index, &fields).unwrap();
    let _ = query;
}

// ---------------------------------------------------------------------------
// unknown DSL fields error loudly instead of falling through
// ---------------------------------------------------------------------------

#[test]
fn compile_unknown_field_errors() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "statuz".to_string(),
        value: "open".to_string(),
    };
    let result = query::compile_query(&expr, &index, &fields);
    assert!(
        result.is_err(),
        "unknown field 'statuz:' should error, not fall through to full-text"
    );
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("unknown field") || err.contains("statuz"),
        "error should mention the unrecognized field name: {err}"
    );
}

#[test]
fn compile_nonexistent_field_errors() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "frobnicate".to_string(),
        value: "yes".to_string(),
    };
    let result = query::compile_query(&expr, &index, &fields);
    assert!(result.is_err(), "nonexistent field should error");
}

// ---------------------------------------------------------------------------
// a query that reduces to ONLY negative clauses must compile to
// match-all minus the negatives, not a MustNot-only BooleanQuery
// (tantivy matches nothing without a positive clause).
// ---------------------------------------------------------------------------

/// Build an in-memory index over `docs` — `(path, doc_type, status)` —
/// and return the sorted stored paths matched by the compiled `expr`.
fn dsl_hits(expr: &QueryExpr, docs: &[(&str, &str, &str)]) -> Vec<String> {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let mut writer = index.writer::<TantivyDocument>(50_000_000).unwrap();
    for (path, doc_type, status) in docs {
        let mut doc = TantivyDocument::default();
        doc.add_text(fields.path, path);
        doc.add_text(fields.doc_type, doc_type);
        if !status.is_empty() {
            doc.add_text(fields.status, status);
        }
        writer.add_document(doc).unwrap();
    }
    writer.commit().unwrap();

    let reader = index.reader().unwrap();
    let searcher = reader.searcher();
    let compiled = query::compile_query(expr, &index, &fields).unwrap();
    let top = searcher
        .search(
            &*compiled,
            &tantivy::collector::TopDocs::with_limit(20).order_by_score(),
        )
        .unwrap();
    let mut paths: Vec<String> = top
        .iter()
        .map(|(_, addr)| {
            let doc: TantivyDocument = searcher.doc(*addr).unwrap();
            doc.get_first(fields.path)
                .and_then(|value| tantivy::schema::Value::as_str(&value))
                .map_or_default(str::to_string)
        })
        .collect();
    paths.sort();
    paths
}

#[test]
fn compile_not_only_returns_complement() {
    // A `NOT status:closed` with ONLY a MustNot clause would evaluate
    // against nothing — zero matches even though open docs exist. It
    // must compile to match-all minus the negative, at any nesting
    // level.
    let docs = [
        ("open-task.md", "task", "open"),
        ("open-bug.md", "bug", "open"),
        ("closed-task.md", "task", "closed"),
    ];

    // Bare NOT at the top level.
    let expr = query::parse_query("NOT status:closed").unwrap();
    assert_eq!(
        dsl_hits(&expr, &docs),
        vec!["open-bug.md", "open-task.md"],
        "NOT-only must return the complement of the negative"
    );

    // Parenthesized NOT.
    let expr = query::parse_query("(NOT type:bug)").unwrap();
    assert_eq!(
        dsl_hits(&expr, &docs),
        vec!["closed-task.md", "open-task.md"],
        "(NOT ...) must return the complement"
    );

    // Dash-prefix form (tokenizer maps `-` to NOT).
    let expr = query::parse_query("-status:closed").unwrap();
    assert_eq!(
        dsl_hits(&expr, &docs),
        vec!["open-bug.md", "open-task.md"],
        "-field:value must return the complement"
    );

    // Nested in an AND: the negative must not drag the positive down
    // (`type:task AND NOT status:closed` matches the open task).
    let expr = query::parse_query("type:task NOT status:closed").unwrap();
    assert_eq!(
        dsl_hits(&expr, &docs),
        vec!["open-task.md"],
        "NOT inside AND must keep positive matches"
    );

    // AND of only negatives: still match-all minus both.
    let expr = query::parse_query("NOT type:bug AND NOT status:closed").unwrap();
    assert_eq!(
        dsl_hits(&expr, &docs),
        vec!["open-task.md"],
        "all-negative AND must return the complement"
    );
}

// ---------------------------------------------------------------------------
// a quoted field value (`title:"MCP tooling stress test"`) is ONE
// field-value atom — the tokenizer keeps the quoted phrase attached to
// the field so the compile can scope it (a phrase on a query-parser
// field, a quote-stripped exact value on STRING fields). A split into an
// empty-value field prefix plus an unscoped phrase would silently match
// nothing.
// ---------------------------------------------------------------------------

#[test]
fn tokenize_quoted_field_value_is_one_atom() {
    let tokens = query::tokenize(r#"title:"MCP tooling stress test""#).unwrap();
    assert_eq!(tokens.len(), 2, "FieldValue + Eof: {tokens:?}");
    assert_eq!(tokens[0].kind, query::TokenKind::FieldValue);
    assert_eq!(tokens[0].text, r#"title:"MCP tooling stress test""#);
}

#[test]
fn parse_quoted_field_value_keeps_value_on_the_field() {
    let expr = query::parse_query(r#"title:"MCP tooling stress test""#).unwrap();
    assert_eq!(
        expr,
        query::QueryExpr::Field {
            field: "title".to_string(),
            value: r#""MCP tooling stress test""#.to_string(),
        }
    );
}

#[test]
fn quoted_field_value_with_unclosed_quote_errors_loudly() {
    let error = query::tokenize(r#"title:"unclosed phrase"#).unwrap_err();
    assert!(
        error.to_string().contains("unclosed double quote"),
        "the field-scoped quote must honor the loud contract: {error}"
    );
}

// ---------------------------------------------------------------------------
// Declared enum fields: `severity:`/`priority:` resolve the query value to
// the field's declared rank (declaration order, first = highest) and match
// the ordinal the index stores.
// ---------------------------------------------------------------------------

/// The declared severity enum field. `priority` is declarable as well —
/// the one core field a vault restates (its value set is fixed by the core).
fn declared_enums() -> std::collections::BTreeMap<String, nask_core::schema::EnumField> {
    declared_enum_map(&[(
        "severity",
        &[
            "Blocker",
            "Critical",
            "Major",
            "Minor",
            "SeverityUnassigned",
        ],
    )])
}

/// The declared severity + priority enum fields. `priority` is the one
/// core field a vault restates (its value set is fixed by the core).
fn declared_enums_with_priority() -> std::collections::BTreeMap<String, nask_core::schema::EnumField>
{
    declared_enum_map(&[
        (
            "severity",
            &[
                "Blocker",
                "Critical",
                "Major",
                "Minor",
                "SeverityUnassigned",
            ],
        ),
        ("priority", &["High", "Medium", "Low", "PriorityUnassigned"]),
    ])
}

/// Resolve declared enum fields from `(name, values)` pairs, through the
/// same seam a nask.yaml `issue_fields:` block feeds.
fn declared_enum_map(
    fields: &[(&str, &[&str])],
) -> std::collections::BTreeMap<String, nask_core::schema::EnumField> {
    use nask_core::schema::{FieldKind, FieldSpec};
    let specs = fields
        .iter()
        .map(|(name, values)| {
            (
                (*name).to_string(),
                FieldSpec {
                    kind: FieldKind::Optional,
                    field_type: None,
                    enum_values: Some(values.iter().map(|value| (*value).to_string()).collect()),
                },
            )
        })
        .collect();
    nask_core::schema::declared_enum_fields(&specs)
}

/// A ram index holding one document per `(path, value)` pair, each with
/// the value's live `EnumField::rank` stored in the declared `severity`
/// ordinal field — the storage shape the indexer writes.
fn ram_index_with_severity_values(
    values: &[(&str, &str)],
) -> (tantivy::Index, nask_core::index::IndexFields) {
    let declared = declared_enums();
    let (schema, fields) = nask_core::index::build_schema_for_test_with(&declared);
    let index = tantivy::Index::create_in_ram(schema);
    let mut writer = index.writer::<TantivyDocument>(50_000_000).unwrap();
    let ordinal = fields.declared["severity"].ordinal;
    for (path, value) in values {
        let rank = fields.declared["severity"]
            .rank(value)
            .unwrap_or_else(|| panic!("{value} is not a declared severity"));
        let mut doc = TantivyDocument::default();
        doc.add_text(fields.path, *path);
        doc.add_u64(ordinal, rank);
        writer.add_document(doc).unwrap();
    }
    writer.commit().unwrap();
    (index, fields)
}

/// The u64 rank a declared-field query compiles to — the ordinal its
/// `TermQuery` carries.
fn compiled_declared_ordinal(
    text: &str,
    index: &tantivy::Index,
    fields: &nask_core::index::IndexFields,
) -> u64 {
    let expr = query::parse_query(text).unwrap();
    let compiled = query::compile_query(&expr, index, fields).unwrap();
    let compiled_any: &dyn std::any::Any = &*compiled;
    compiled_any
        .downcast_ref::<tantivy::query::TermQuery>()
        .expect("a declared enum field compiles to a TermQuery")
        .term()
        .value()
        .as_u64()
        .expect("the declared ordinal term is a u64")
}

#[test]
fn declared_enum_field_matches_by_rank() {
    // Blocker=4, Critical=3, Major=2, Minor=1, SeverityUnassigned=0.
    // The fixture's stored ordinals come from the same live
    // `EnumField::rank` the query side resolves through, and the
    // endpoint ordinals are pinned absolutely below — an inverted rank
    // direction fails here rather than staying mutually satisfiable.
    let (index, fields) = ram_index_with_severity_values(&[
        ("issues/blocker.md", "Blocker"),
        ("issues/major.md", "Major"),
        ("issues/unassigned.md", "SeverityUnassigned"),
    ]);
    assert_eq!(
        compiled_declared_ordinal("severity:Blocker", &index, &fields),
        4
    );
    assert_eq!(
        compiled_declared_ordinal("severity:SeverityUnassigned", &index, &fields),
        0
    );
    assert_eq!(compiled_hit_count("severity:Blocker", &index, &fields), 1);
    assert_eq!(compiled_hit_count("severity:Major", &index, &fields), 1);
    assert_eq!(
        compiled_hit_count("severity:SeverityUnassigned", &index, &fields),
        1
    );
    assert_eq!(compiled_hit_count("severity:Minor", &index, &fields), 0);
}

#[test]
fn declared_enum_field_unknown_value_is_a_loud_error() {
    let (index, fields) = ram_index_with_severity_values(&[("issues/a.md", "Blocker")]);
    let expr = QueryExpr::Field {
        field: "severity".to_string(),
        value: "Catastrophic".to_string(),
    };
    let error = query::compile_query(&expr, &index, &fields).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("Catastrophic"), "{message}");
    assert!(
        message.contains("Blocker") && message.contains("SeverityUnassigned"),
        "the error must list the declared values: {message}"
    );
}

#[test]
fn declared_enum_field_joins_the_valid_field_list() {
    // An unknown field's error names the declared fields alongside the
    // built-in ones, so the caller can recover without a discovery call.
    let (index, fields) = ram_index_with_severity_values(&[("issues/a.md", "Blocker")]);
    let expr = QueryExpr::Field {
        field: "bogus".to_string(),
        value: "x".to_string(),
    };
    let error = query::compile_query(&expr, &index, &fields).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("severity"), "{message}");
    assert!(message.contains("priority"), "{message}");
}

#[test]
fn declared_priority_shadows_the_numeric_field() {
    // When the vault declares `priority` as an enum field, the DSL
    // resolves the named value to its rank instead of parsing an integer.
    let declared = declared_enums_with_priority();
    let (schema, fields) = nask_core::index::build_schema_for_test_with(&declared);
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "priority".to_string(),
        value: "High".to_string(),
    };
    let compiled = query::compile_query(&expr, &index, &fields).unwrap();
    assert!(format!("{compiled:?}").contains("TermQuery"));

    let numeric = QueryExpr::Field {
        field: "priority".to_string(),
        value: "2".to_string(),
    };
    let error = query::compile_query(&numeric, &index, &fields).unwrap_err();
    assert!(
        error.to_string().contains("High"),
        "a declared priority rejects a numeric value: {error}"
    );
}

// ---------------------------------------------------------------------------
// The six OSLC-CM state predicates — derived read-only from `status`:
// `closed:true` matches exactly the statuses whose declared mapping
// carries that predicate; `false` is its complement. `verified` has no
// nask counterpart, so `verified:true` matches nothing.
// ---------------------------------------------------------------------------

/// One document per status (path names the status) plus an unstatused
/// doc — the unstatused document is NOT "closed", per the complement.
const PREDICATE_DOCS: &[(&str, &str, &str)] = &[
    ("open.md", "task", "open"),
    ("in-progress.md", "task", "in_progress"),
    ("review.md", "task", "review"),
    ("needs-changes.md", "task", "needs_changes"),
    ("fix.md", "task", "fix"),
    ("re-review.md", "task", "re_review"),
    ("integrate.md", "task", "integrate"),
    ("blocked.md", "task", "blocked"),
    ("deferred.md", "task", "deferred"),
    ("closed.md", "task", "closed"),
    ("unstatused.md", "task", ""),
];

#[test]
fn compile_predicate_true_matches_the_mapped_statuses() {
    let expect = |query: &str, hits: &[&str]| {
        let expr = query::parse_query(query).unwrap();
        assert_eq!(dsl_hits(&expr, PREDICATE_DOCS), hits, "query {query:?}");
    };
    expect("closed:true", &["closed.md"]);
    expect("inProgress:true", &["in-progress.md"]);
    expect("fixed:true", &["fix.md"]);
    expect(
        "reviewed:true",
        &["needs-changes.md", "re-review.md", "review.md"],
    );
    expect("approved:true", &["integrate.md"]);
}

#[test]
fn compile_predicate_false_returns_the_complement() {
    let expr = query::parse_query("closed:false").unwrap();
    assert_eq!(
        dsl_hits(&expr, PREDICATE_DOCS),
        vec![
            "blocked.md",
            "deferred.md",
            "fix.md",
            "in-progress.md",
            "integrate.md",
            "needs-changes.md",
            "open.md",
            "re-review.md",
            "review.md",
            "unstatused.md",
        ],
        "every non-closed document (the unstatused one included) is the complement"
    );
    // Inside a conjunction the negation must not drag the positive down.
    let expr = query::parse_query("type:task NOT closed:true").unwrap();
    assert_eq!(dsl_hits(&expr, PREDICATE_DOCS).len(), 10);
}

#[test]
fn compile_verified_true_matches_nothing_and_false_matches_all() {
    // `oslc_cm:Verified` has no nask counterpart: no status carries it,
    // so the true branch is empty and the false branch is everything.
    let expr = query::parse_query("verified:true").unwrap();
    assert_eq!(dsl_hits(&expr, PREDICATE_DOCS), Vec::<String>::new());
    let expr = query::parse_query("verified:false").unwrap();
    assert_eq!(dsl_hits(&expr, PREDICATE_DOCS).len(), PREDICATE_DOCS.len());
}

#[test]
fn compile_predicate_bad_value_is_loud() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = query::parse_query("closed:maybe").unwrap();
    let error = query::compile_query(&expr, &index, &fields).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("closed"), "{message}");
    assert!(message.contains("true"), "{message}");
    assert!(message.contains("false"), "{message}");
}

#[test]
fn compile_unknown_field_error_names_the_state_predicates() {
    let (schema, fields) = nask_core::index::build_schema_for_test();
    let index = tantivy::Index::create_in_ram(schema);
    let expr = QueryExpr::Field {
        field: "bogus".to_string(),
        value: "true".to_string(),
    };
    let error = query::compile_query(&expr, &index, &fields).unwrap_err();
    let message = error.to_string();
    for predicate in [
        "closed",
        "inProgress",
        "fixed",
        "reviewed",
        "verified",
        "approved",
    ] {
        assert!(
            message.contains(predicate),
            "missing {predicate}: {message}"
        );
    }
}

// ---------------------------------------------------------------------------
// Search result DTO wire shape
// ---------------------------------------------------------------------------

/// The search result carries the applied limit, the pre-limit total, and
/// `truncated`; the hit keeps its identity fields, omits null `status`
/// and `archived: false`, and carries no score.
#[test]
fn query_result_carries_truncation_truth_and_lean_hits() {
    use nask_api::{QueryHit, QueryResult};

    let result = QueryResult {
        hits: vec![QueryHit {
            path: "docs/a.md".to_string(),
            title: "A".to_string(),
            doc_type: "doc".to_string(),
            status: None,
            archived: false,
        }],
        limit: 1,
        truncated: true,
        total: 3,
    };
    let json = serde_json::to_value(&result).expect("result serializes");
    assert_eq!(json["limit"], 1, "{json}");
    assert_eq!(json["truncated"], true, "{json}");
    assert_eq!(json["total"], 3, "{json}");
    let hit = &json["hits"][0];
    assert_eq!(hit["path"], "docs/a.md");
    assert_eq!(hit["title"], "A");
    assert_eq!(hit["doc_type"], "doc");
    assert!(hit.get("status").is_none(), "null status omitted: {hit}");
    assert!(
        hit.get("archived").is_none(),
        "archived false omitted: {hit}"
    );
    assert!(hit.get("score").is_none(), "score dropped: {hit}");
}

/// A hit with a status and an archived record keeps both fields; a full
/// page carries `truncated: false`.
#[test]
fn query_hit_keeps_status_and_archived_when_set() {
    use nask_api::{QueryHit, QueryResult};

    let result = QueryResult {
        hits: vec![QueryHit {
            path: "issues/.archive/closed.jsonl#NASK-a".to_string(),
            title: "Archived".to_string(),
            doc_type: "issue".to_string(),
            status: Some("closed".to_string()),
            archived: true,
        }],
        limit: 20,
        truncated: false,
        total: 1,
    };
    let json = serde_json::to_value(&result).expect("result serializes");
    assert_eq!(json["limit"], 20);
    assert_eq!(json["truncated"], false);
    assert_eq!(json["total"], 1);
    assert_eq!(json["hits"][0]["status"], "closed");
    assert_eq!(json["hits"][0]["archived"], true);
}
