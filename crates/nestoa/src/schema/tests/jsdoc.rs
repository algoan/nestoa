//! Tests of JSDoc: @internal, examples, deprecation and docs on $ref properties.

use super::*;

#[test]
fn internal_jsdoc_omits_property_from_schema() {
    // `@internal` and `@private` mark implementation-only members that are
    // stripped at runtime (toJSON / formatLean) and must not appear on the wire.
    let (project, dir) = project_from(&[(
        "dto.ts",
        "export class Dto {\n  /** Public field */\n  name?: string;\n  /**\n   * Raw data from the supplier\n   * @internal\n   */\n  rawData?: string;\n  /** @private */\n  secret?: string;\n}",
    )]);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let dto_file = dir.join("dto.ts");
    let (decl_file, sym) = project.resolve(&dto_file, "Dto").expect("resolve Dto");
    let schema = ctx.symbol_to_schema(&decl_file, &sym);
    let props = schema
        .get("properties")
        .and_then(|p| p.as_object())
        .expect("properties");
    assert!(props.contains_key("name"), "public field kept");
    assert!(!props.contains_key("rawData"), "@internal field dropped");
    assert!(!props.contains_key("secret"), "@private field dropped");
}

#[test]
fn internal_property_is_not_marked_required() {
    // A required-by-syntax member that is `@internal` should neither appear
    // in `properties` nor leak into `required`.
    let (project, dir) = project_from(&[(
        "iface.ts",
        "export interface Iface {\n  keep: string;\n  /** @internal */\n  drop: string;\n}",
    )]);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let iface_file = dir.join("iface.ts");
    let (decl_file, sym) = project
        .resolve(&iface_file, "Iface")
        .expect("resolve Iface");
    let schema = ctx.symbol_to_schema(&decl_file, &sym);
    let props = schema
        .get("properties")
        .and_then(|p| p.as_object())
        .unwrap();
    assert!(props.contains_key("keep"));
    assert!(!props.contains_key("drop"));
    let required: Vec<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    assert_eq!(required, vec!["keep"]);
}

#[test]
fn documented_ref_property_hoists_ref_into_allof() {
    // A `$ref` with a `description` sibling: 3.0 tooling drops the sibling
    // (Swagger Editor's "All other properties in a $ref object are ignored"),
    // so the reference has to move into an `allOf` branch.
    let (project, dir) = project_from(&[
        ("kind.ts", "export interface Kind { label: string; }"),
        (
            "dto.ts",
            "import { Kind } from './kind';\nexport class Dto {\n  /** Account's type */\n  kind?: Kind;\n  /** Plain field */\n  name?: string;\n}",
        ),
    ]);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let dto_file = dir.join("dto.ts");
    let (decl_file, sym) = project.resolve(&dto_file, "Dto").expect("resolve Dto");
    let schema = ctx.symbol_to_schema(&decl_file, &sym);
    let kind = schema
        .get("properties")
        .and_then(|p| p.get("kind"))
        .unwrap();
    assert!(
        kind.get("$ref").is_none(),
        "no bare $ref beside siblings, got {kind}"
    );
    assert_eq!(
        kind.pointer("/allOf/0/$ref").and_then(|v| v.as_str()),
        Some("#/components/schemas/Kind"),
        "reference kept as an allOf branch, got {kind}"
    );
    assert_eq!(
        kind.get("description").and_then(|v| v.as_str()),
        Some("Account's type")
    );
    // An undocumented reference stays a bare $ref — nothing to carry.
    let (project2, dir2) = project_from(&[
        ("kind.ts", "export interface Kind { label: string; }"),
        (
            "dto.ts",
            "import { Kind } from './kind';\nexport class Dto {\n  kind?: Kind;\n}",
        ),
    ]);
    let mut components2 = ComponentSchemas::default();
    let mut ctx2 = SchemaCtx {
        project: &project2,
        components: &mut components2,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let dto_file2 = dir2.join("dto.ts");
    let (decl_file2, sym2) = project2.resolve(&dto_file2, "Dto").expect("resolve Dto");
    let bare = ctx2.symbol_to_schema(&decl_file2, &sym2);
    assert_eq!(
        bare.pointer("/properties/kind/$ref")
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/Kind"),
        "undocumented reference stays bare, got {bare}"
    );
}

#[test]
fn jsdoc_before_export_and_decorators_documents_the_declaration() {
    let (project, dir) = project_from(&[(
        "dto.ts",
        "/** A widget */\nexport interface Widget { id: string; }\n\
         /** A gadget */\n@Schema()\nexport class Gadget { id: string; }\n\
         /** A colour */\nexport enum Colour { Red = 'red' }\n\
         /** A part */\n@Schema()\nclass Part { id: string; }\n\
         export { Part };\n\
         /** A child */\nexport interface Child extends Widget { name: string; }\n\
         /** A sub-part */\n@Schema()\nexport class SubPart extends Part { name: string; }",
    )]);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    for (name, doc) in [
        ("Widget", "A widget"),
        ("Gadget", "A gadget"),
        ("Colour", "A colour"),
        ("Part", "A part"),
        ("Child", "A child"),
        ("SubPart", "A sub-part"),
    ] {
        let (decl_file, sym) = project.resolve(&dir.join("dto.ts"), name).expect(name);
        let schema = ctx.symbol_to_schema(&decl_file, &sym);
        assert_eq!(
            schema.get("description"),
            Some(&json!(doc)),
            "{name}: {schema}"
        );
    }
}

#[test]
fn jsdoc_examples_take_the_property_type() {
    let [book] = lower_all(
        "",
        "export enum Code { A = '123' }\n\
         export type Shelf = string;\n\
         export class Book {\n\
         /** @example 42 */ pages: number;\n\
         /** @example true */ draft: boolean;\n\
         /** @example [\"poetry\", \"drama\"] */ tags: string[];\n\
         /** @example 9780306406157 */ isbn: string;\n\
         /** @example 12 */ edition: string | null;\n\
         /** @example 'Dune' */ title: string;\n\
         /** @example \"Herbert\" */ author: string;\n\
         /** @example 2024-01-31 */ publishedOn: string;\n\
         /** @example 123 */ code: Code;\n\
         /** @example 7 */ shelf: Shelf | null;\n\
         /**\n * @example\n * {\n *   \"shelf\": \"B2\"\n * }\n */\n\
         location: { shelf: string };\n\
         }",
        &["Book"],
    )
    .try_into()
    .unwrap();
    let example = |p: &str| book["properties"][p]["example"].clone();
    assert_eq!(example("pages"), json!(42), "got {book}");
    assert_eq!(example("draft"), json!(true));
    assert_eq!(example("tags"), json!(["poetry", "drama"]));
    assert_eq!(example("isbn"), json!("9780306406157"));
    assert_eq!(example("edition"), json!("12"));
    assert_eq!(example("title"), json!("Dune"));
    assert_eq!(example("author"), json!("Herbert"));
    assert_eq!(example("publishedOn"), json!("2024-01-31"));
    assert_eq!(example("location"), json!({"shelf": "B2"}));
    assert_eq!(example("code"), json!("123"));
    assert_eq!(example("shelf"), json!("7"));
}

#[test]
fn jsdoc_deprecation_reason_extends_an_inherited_description() {
    let [copy] = lower_all(
        "",
        "export class Book {\n\
         /** The book id */ id: string;\n\
         }\n\
         export class BookCopy {\n\
         /** @deprecated Use {@link BookCopy.key} */ id: Book['id'];\n\
         }",
        &["BookCopy"],
    )
    .try_into()
    .unwrap();
    let id = &copy["properties"]["id"];
    assert_eq!(
        id["description"],
        json!("The book id\n\nDeprecated: Use BookCopy.key"),
        "got {copy}"
    );
    assert_eq!(id["deprecated"], json!(true));
}

#[test]
fn jsdoc_deprecation_reason_and_links_reach_the_description() {
    let [book] = lower_all(
        "",
        "export class Book {\n\
         /**\n * The shelf, see {@link Shelf}.\n * @deprecated Use {@link Book.location} instead\n */\n\
         shelf: string;\n\
         }",
        &["Book"],
    )
    .try_into()
    .unwrap();
    let shelf = &book["properties"]["shelf"];
    assert_eq!(
        shelf["description"],
        json!("The shelf, see Shelf.\n\nDeprecated: Use Book.location instead"),
        "got {book}"
    );
    assert_eq!(shelf["deprecated"], json!(true));
}
