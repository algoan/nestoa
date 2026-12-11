//! Tests of JSDoc parsing and comment lookup.

use super::*;

use serde_json::json;
use swc_common::{FileName, SourceMap, sync::Lrc};
use swc_ecma_ast::EsVersion;
use swc_ecma_parser::{StringInput, Syntax, TsSyntax, lexer::Lexer};

/// The JSDoc of the token starting at `marker`. Only lexes, so a fragment
/// that isn't a valid module still works.
fn doc_before(source: &str, marker: &str) -> Option<JsDoc> {
    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(FileName::Anon.into(), source.to_string());
    let comments = SingleThreadedComments::default();
    let syntax = Syntax::Typescript(TsSyntax {
        decorators: true,
        ..Default::default()
    });
    Lexer::new(
        syntax,
        EsVersion::EsNext,
        StringInput::from(&*fm),
        Some(&comments),
    )
    .for_each(drop);
    let lo = fm.start_pos.0 + source.find(marker).expect("marker") as u32;
    DocComments::new(source, fm.start_pos, comments).jsdoc(BytePos(lo))
}

#[test]
fn plain_block_comment_never_borrows_an_earlier_jsdoc() {
    let source = "/** List */\nlist() {}\n/* plain */\n@Delete(':id')\nremove() {}";
    assert!(doc_before(source, "@Delete").is_none());
}

#[test]
fn plain_block_comment_after_a_jsdoc_is_skipped() {
    let source = "/** Read */\n/* note */\n@Get()\nread() {}";
    let doc = doc_before(source, "@Get").expect("doc");
    assert_eq!(doc.summary.as_deref(), Some("Read"));
}

#[test]
fn comment_opener_in_a_string_or_line_comment_is_ignored() {
    let source = "const marker = \"/*\"; // see /*\n/** Read */\nread() {}";
    let doc = doc_before(source, "read").expect("doc");
    assert_eq!(doc.summary.as_deref(), Some("Read"));
    let url = "const u = \"http://x\"; /** Write */\nwrite() {}";
    let doc = doc_before(url, "write").expect("doc");
    assert_eq!(doc.summary.as_deref(), Some("Write"));
}

#[test]
fn comment_opener_in_a_multi_line_template_is_ignored() {
    let source = "const m = `\n/*`;\n/** Read */\nread() {}";
    let doc = doc_before(source, "read").expect("doc");
    assert_eq!(doc.summary.as_deref(), Some("Read"));
}

#[test]
fn comment_opener_inside_a_jsdoc_is_text() {
    let source = "/** Match a/*b */\nread() {}";
    let doc = doc_before(source, "read").expect("doc");
    assert_eq!(doc.summary.as_deref(), Some("Match a/*b"));
}

#[test]
fn parses_summary_and_param() {
    let raw =
        "\n * Do the thing\n *\n * @param id the identifier\n * @deprecated use other instead\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(doc.summary.as_deref(), Some("Do the thing"));
    assert!(doc.deprecated);
    assert_eq!(doc.deprecated_reason.as_deref(), Some("use other instead"));
    assert_eq!(
        doc.params.get("id").map(|s| s.as_str()),
        Some("the identifier")
    );
}

#[test]
fn parses_route_mapping_attached_brace() {
    // The brace opens with no space after the tag name, and other tags
    // surround it — both must still parse.
    let raw = "\n * List pets\n * @route-mapping{\n * 'cats': Cat\n * 'dogs': Dog\n * 'birds': Bird\n * }\n * @param id the identifier\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(doc.summary.as_deref(), Some("List pets"));
    assert_eq!(
        doc.route_mapping,
        vec![
            ("cats".to_string(), "Cat".to_string()),
            ("dogs".to_string(), "Dog".to_string()),
            ("birds".to_string(), "Bird".to_string()),
        ]
    );
    // The surrounding tag is unaffected by the new boundary handling.
    assert_eq!(
        doc.params.get("id").map(|s| s.as_str()),
        Some("the identifier")
    );
}

#[test]
fn parses_route_mapping_with_space_and_multi_segment_keys() {
    // A space before the brace, double quotes, and multi-segment suffixes.
    let raw = "\n * @route-mapping {\n * \"cats/latest\": Cat,\n * \"dogs/latest\": Dog\n * }\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(
        doc.route_mapping,
        vec![
            ("cats/latest".to_string(), "Cat".to_string()),
            ("dogs/latest".to_string(), "Dog".to_string()),
        ]
    );
}

#[test]
fn no_route_mapping_leaves_field_empty() {
    assert!(
        JsDoc::parse("\n * Just a summary\n ")
            .route_mapping
            .is_empty()
    );
}

#[test]
fn parses_throws_tag_variants() {
    let raw = "\n * Trigger the thing\n * @throws 409 Conflict when already published\n * @throws {422} author disabled\n * @throws 404\n * @exception {ConflictException} no numeric code, skipped\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(
        doc.throws,
        vec![
            (409, Some("Conflict when already published".to_string())),
            (422, Some("author disabled".to_string())),
            (404, None),
        ]
    );
}

#[test]
fn no_throws_leaves_field_empty() {
    assert!(JsDoc::parse("\n * Just a summary\n ").throws.is_empty());
}

#[test]
fn parses_param_forms() {
    let raw = "\n * @param {string} title the title\n * @param pages - the page count\n * @param [isbn] optional ISBN\n * @param {Array<{a: string}>} [tags=[]] - the tags\n * @param draft\n ";
    let doc = JsDoc::parse(raw);
    let param = |n: &str| doc.params.get(n).map(String::as_str);
    assert_eq!(param("title"), Some("the title"));
    assert_eq!(param("pages"), Some("the page count"));
    assert_eq!(param("isbn"), Some("optional ISBN"));
    assert_eq!(param("tags"), Some("the tags"));
    assert_eq!(param("draft"), Some(""));
    assert_eq!(doc.params.len(), 5);
    let doc =
        JsDoc::parse("\n * @param [prefix=\"[\"] - opening\n * @param [suffix=\"]\"] - closing\n ");
    assert_eq!(
        doc.params.get("prefix").map(String::as_str),
        Some("opening")
    );
    assert_eq!(
        doc.params.get("suffix").map(String::as_str),
        Some("closing")
    );
    let doc = JsDoc::parse(" @param id: the id ");
    assert_eq!(doc.params.get("id").map(String::as_str), Some("the id"));
}

#[test]
fn only_a_tag_shaped_word_opens_a_tag() {
    let raw = "\n * Wraps the client of\n * @nestjs/common and\n * @Injectable services.\n * @deprecated\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(
        doc.summary.as_deref(),
        Some("Wraps the client of\n@nestjs/common and\n@Injectable services.")
    );
    assert!(doc.deprecated);
}

#[test]
fn example_body_is_kept_verbatim() {
    let raw = "\n * Find a book\n * @example\n * @Get(':id')\n * find() {\n *   return 1;\n * }\n * @param id the id\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(
        doc.example.as_deref(),
        Some("@Get(':id')\nfind() {\n  return 1;\n}")
    );
    assert_eq!(doc.params.get("id").map(String::as_str), Some("the id"));
}

#[test]
fn a_code_fence_hides_tags() {
    let raw = "\n * @example\n * ```ts\n * @param x\n * ```\n * @deprecated\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(doc.example.as_deref(), Some("```ts\n@param x\n```"));
    assert!(doc.params.is_empty());
    assert!(doc.deprecated);
}

#[test]
fn a_tag_name_may_end_with_punctuation() {
    let doc = JsDoc::parse("\n * @deprecated: use v2\n ");
    assert_eq!(doc.deprecated_reason.as_deref(), Some("use v2"));
    assert!(JsDoc::parse(" @deprecated. ").deprecated);
    let doc = JsDoc::parse("\n * @example:{\"shelf\": \"B2\"}\n ");
    assert_eq!(doc.example.as_deref(), Some("{\"shelf\": \"B2\"}"));
    let doc = JsDoc::parse("\n * @route-mapping:{ 'cats': Cat }\n ");
    assert_eq!(
        doc.route_mapping,
        vec![("cats".to_string(), "Cat".to_string())]
    );
    let doc = JsDoc::parse("\n * Mail\n * @example.com domain\n ");
    assert_eq!(doc.summary.as_deref(), Some("Mail\n@example.com domain"));
}

#[test]
fn any_tag_line_can_open_a_fence() {
    let raw = "\n * @description ```ts\n * @internal\n * ```\n * @deprecated\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(doc.description.as_deref(), Some("```ts\n@internal\n```"));
    assert!(!doc.internal);
    assert!(doc.deprecated);
}

#[test]
fn a_fence_after_a_param_name_or_status_hides_tags() {
    for tag in ["@param id", "@throws 404"] {
        let raw = format!("\n * {tag} ```ts\n * @deprecated\n * ```\n * @internal\n ");
        let doc = JsDoc::parse(&raw);
        assert!(!doc.deprecated, "{tag}");
        assert!(doc.internal, "{tag}");
    }
}

#[test]
fn backticks_in_a_string_open_no_fence() {
    for example in ["{\"content\":\"```\"}", "{\"content\":\" ```\"}"] {
        let doc = JsDoc::parse(&format!("\n * @example {example}\n * @internal\n "));
        assert_eq!(doc.example.as_deref(), Some(example));
        assert!(doc.internal, "{example}");
    }
}

#[test]
fn a_longer_fence_holds_a_shorter_one() {
    let raw =
        "\n * @example\n * ````md\n * ```ts\n * @internal\n * ```\n * ````\n * @deprecated\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(
        doc.example.as_deref(),
        Some("````md\n```ts\n@internal\n```\n````")
    );
    assert!(!doc.internal);
    assert!(doc.deprecated);
}

#[test]
fn inline_code_opens_no_fence() {
    let doc = JsDoc::parse("\n * ```npm``` is the tool\n * @deprecated\n ");
    assert_eq!(doc.summary.as_deref(), Some("```npm``` is the tool"));
    assert!(doc.deprecated);
    let doc = JsDoc::parse("\n * @example ```{\"a\": 1}```\n * @deprecated\n ");
    assert_eq!(doc.example.as_deref(), Some("```{\"a\": 1}```"));
    assert!(doc.deprecated);
}

#[test]
fn inline_code_on_a_tag_line_opens_no_fence() {
    let doc = JsDoc::parse("\n * @deprecated ```old``` is gone\n * @param id the id\n ");
    assert_eq!(doc.params.get("id").map(String::as_str), Some("the id"));
}

#[test]
fn a_leading_bold_keeps_its_stars() {
    let doc = JsDoc::parse("\n * **Note**: read only\n ");
    assert_eq!(doc.summary.as_deref(), Some("**Note**: read only"));
    let doc = JsDoc::parse(" **Note**: read only ");
    assert_eq!(doc.summary.as_deref(), Some("**Note**: read only"));
}

#[test]
fn a_fence_opened_on_the_tag_line_hides_tags() {
    let raw = "\n * @example ```json\n * {\"a\": 1}\n * @param x\n * ```\n * @deprecated\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(
        doc.example.as_deref(),
        Some("```json\n{\"a\": 1}\n@param x\n```")
    );
    assert!(doc.params.is_empty());
    assert!(doc.deprecated);
}

#[test]
fn example_on_the_tag_line_keeps_its_nesting() {
    let doc = JsDoc::parse("\n * @example book:\n *   title: Dune\n ");
    assert_eq!(doc.example.as_deref(), Some("book:\n  title: Dune"));
    let doc = JsDoc::parse("@example book:\n  title: Dune\n");
    assert_eq!(doc.example.as_deref(), Some("book:\n  title: Dune"));
}

#[test]
fn example_without_gutter_keeps_its_indentation() {
    let raw = "\n    Find a book\n    @example\n    book:\n      title: Dune\n  ";
    let doc = JsDoc::parse(raw);
    assert_eq!(doc.summary.as_deref(), Some("Find a book"));
    assert_eq!(doc.example.as_deref(), Some("book:\n  title: Dune"));
    let raw = "\n      @example book:\n        title: Dune\n  ";
    let doc = JsDoc::parse(raw);
    assert_eq!(doc.example.as_deref(), Some("book:\n  title: Dune"));
}

#[test]
fn example_indentation_is_counted_in_characters() {
    let raw = "\n * @example\n *  \u{a0}first\n *   second\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(doc.example.as_deref(), Some("first\nsecond"));
    let raw = "\n * @example\n *   {\n *     \"a\": 1\n *   }\n ";
    let doc = JsDoc::parse(raw);
    assert_eq!(doc.example.as_deref(), Some("{\n  \"a\": 1\n}"));
}

#[test]
fn deprecation_reason_ends_the_description() {
    let doc = JsDoc::parse("\n * Find a book\n * @deprecated Use v2\n ");
    assert_eq!(doc.summary.as_deref(), Some("Find a book"));
    assert_eq!(doc.description.as_deref(), Some("Deprecated: Use v2"));
    let doc = JsDoc::parse("\n * Find\n *\n * Slow.\n * @deprecated Use v2\n ");
    assert_eq!(
        doc.description.as_deref(),
        Some("Slow.\n\nDeprecated: Use v2")
    );
    let doc = JsDoc::parse("\n * Find\n * @deprecated\n ");
    assert_eq!(doc.description, None);
}

#[test]
fn renders_inline_links() {
    assert_eq!(render_links("see {@link Book}"), "see Book");
    assert_eq!(render_links("see {@link Book|the book}"), "see the book");
    assert_eq!(render_links("see {@link Book the book}"), "see the book");
    assert_eq!(render_links("{@linkcode Book.find}"), "`Book.find`");
    assert_eq!(
        render_links("{@link https://example.com/docs Docs} and {@link https://example.com}"),
        "[Docs](https://example.com/docs) and https://example.com"
    );
    assert_eq!(
        render_links("{@linkx Book} {@link Book"),
        "{@linkx Book} {@link Book"
    );
    assert_eq!(render_links("{@link} {@linkcode }"), "{@link} {@linkcode }");
    assert_eq!(
        render_links("{@link |label} {@link |}"),
        "{@link |label} {@link |}"
    );
    assert_eq!(render_links("{@link A {@link B} end"), "{@link A B end");
    assert_eq!(render_links("{@link Book read | write}"), "read | write");
    assert_eq!(render_links("{@link Book | the book}"), "the book");
    assert_eq!(
        render_links("{@link https://example.com/a_(b) Docs}"),
        "[Docs](<https://example.com/a_(b)>)"
    );
    let doc = JsDoc::parse("\n * @param id the {@link Book} id\n * @throws 404 no {@link Book}\n ");
    assert_eq!(
        doc.params.get("id").map(String::as_str),
        Some("the Book id")
    );
    assert_eq!(doc.throws, vec![(404, Some("no Book".to_string()))]);
}

#[test]
fn example_values() {
    assert_eq!(example_value("42", &["number"]), json!(42));
    assert_eq!(example_value("{\"a\": 1}", &[]), json!({"a": 1}));
    assert_eq!(example_value("'hello'", &[]), json!("hello"));
    assert_eq!(example_value("\"hello\"", &["string"]), json!("hello"));
    assert_eq!(
        example_value("hello world", &["number"]),
        json!("hello world")
    );
    assert_eq!(example_value("42", &["string"]), json!("42"));
    assert_eq!(example_value("42", &["string", "number"]), json!(42));
    assert_eq!(example_value("4.5", &["string", "integer"]), json!("4.5"));
    assert_eq!(example_value("1e3", &["integer"]), json!(1000));
    assert_eq!(example_value("2.0", &["integer", "null"]), json!(2));
    assert_eq!(example_value("1000e-3", &["integer"]), json!(1));
    assert_eq!(example_value("1.5e1", &["integer"]), json!(15));
    assert_eq!(
        example_value("1.0000000000000001", &["integer"]),
        json!("1.0000000000000001")
    );
    assert_eq!(example_value("1.5e-1", &["integer"]), json!("1.5e-1"));
    assert_eq!(example_value("0.0e-2", &["integer"]), json!(0));
    assert_eq!(example_value("-0e-2", &["integer"]), json!(0));
    assert_eq!(
        example_value("1e-9223372036854775808", &["integer"]),
        json!("1e-9223372036854775808")
    );
    assert_eq!(
        example_value("9007199254740993.0", &["integer"]),
        json!("9007199254740993.0")
    );
    assert_eq!(
        example_value("[9.007199254740993e15]", &["array"]),
        json!("[9.007199254740993e15]")
    );
    assert_eq!(
        example_value("9007199254740993", &["integer"]),
        json!(9007199254740993u64)
    );
    assert_eq!(example_value("4.5", &["integer", "number"]), json!(4.5));
    assert_eq!(example_value("null", &["string", "null"]), json!(null));
    assert_eq!(example_value("123", &[]), json!("123"));
    assert_eq!(example_value("true", &[]), json!("true"));
    assert_eq!(example_value("[1]", &[]), json!([1]));
    assert_eq!(example_value("42", &["object"]), json!("42"));
    assert_eq!(example_value("1e3", &["number"]), json!(1000.0));
    assert_eq!(
        example_value("12345678901234567890123", &["number"]),
        json!("12345678901234567890123")
    );
    assert_eq!(
        example_value("[12345678901234567890123]", &["array"]),
        json!("[12345678901234567890123]")
    );
    assert_eq!(
        example_value("{\"a\": 12345678901234567890123}", &[]),
        json!("{\"a\": 12345678901234567890123}")
    );
}

#[test]
fn flags_internal_and_private() {
    assert!(JsDoc::parse("\n * Raw data\n * @internal\n ").internal);
    assert!(JsDoc::parse("\n * @private\n ").internal);
    assert!(!JsDoc::parse("\n * Just a description\n ").internal);
}
