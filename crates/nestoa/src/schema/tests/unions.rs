//! Tests of unions, nullability, never/undefined/void, literal types and numeric keys.

use super::*;
use crate::schema::names::js_number_key;

#[test]
fn unions_use_any_of_so_overlapping_members_validate() {
    // A `Child` is also a valid `Base`: under `oneOf` it would match both
    // branches and be rejected.
    let (project, dir) = project_from(&[(
        "dto.ts",
        "export interface Base { id: string; }\nexport interface Child extends Base { name: string; }\nexport interface Dto { item: Base | Child; }",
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
    let (decl_file, sym) = project
        .resolve(&dir.join("dto.ts"), "Dto")
        .expect("resolve Dto");
    let schema = ctx.symbol_to_schema(&decl_file, &sym);
    assert_eq!(
        schema.pointer("/properties/item").unwrap(),
        &json!({"anyOf": [
            {"$ref": "#/components/schemas/Base"},
            {"$ref": "#/components/schemas/Child"}
        ]})
    );
}

#[test]
fn nullable_unions_use_json_schema_null_not_nullable_keyword() {
    // `nullable: true` is a 3.0 keyword with no meaning in the 3.1 document
    // nestoa emits, and beside a `$ref`/`anyOf` it is a no-op even in 3.0.
    let (project, dir) = project_from(&[
        ("kind.ts", "export interface Kind { label: string; }"),
        (
            "dto.ts",
            "import { Kind } from './kind';\nexport interface Dto {\n  name: string | null;\n  kind: Kind | null;\n  state: 'a' | 'b' | null;\n  mixed: string | number | null;\n  maybe?: Kind | undefined;\n}",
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
    let props = schema.get("properties").unwrap();
    assert!(
        !schema.to_string().contains("nullable"),
        "no 3.0 nullable keyword anywhere, got {schema}"
    );

    // A primitive widens its `type` keyword.
    assert_eq!(
        props.pointer("/name/type").unwrap(),
        &json!(["string", "null"])
    );

    // A reference has no type keyword of its own: add a null branch.
    let kind = props.get("kind").unwrap();
    assert_eq!(
        kind.pointer("/anyOf/0/$ref").and_then(|v| v.as_str()),
        Some("#/components/schemas/Kind"),
        "got {kind}"
    );
    assert_eq!(kind.pointer("/anyOf/1/type").unwrap(), &json!("null"));

    // An enum constrains values independently of `type`, so `null` joins both.
    let state = props.get("state").unwrap();
    assert_eq!(state.get("type").unwrap(), &json!(["string", "null"]));
    assert_eq!(state.get("enum").unwrap(), &json!(["a", "b", null]));

    // An anyOf gains an explicit null member rather than a sibling keyword.
    let mixed = props.get("mixed").unwrap();
    let branches = mixed.get("anyOf").and_then(|v| v.as_array()).unwrap();
    assert_eq!(branches.len(), 3, "got {mixed}");
    assert_eq!(branches[2].get("type").unwrap(), &json!("null"));

    // `| undefined` has no wire representation: it must not leak a JSON null
    // into an `anyOf`, and optionality is already carried by `required`.
    assert_eq!(
        props.pointer("/maybe/$ref").and_then(|v| v.as_str()),
        Some("#/components/schemas/Kind"),
        "got {}",
        props.get("maybe").unwrap()
    );
}

#[test]
fn whole_number_literal_types_are_integers() {
    let [holder] = lower_all(
        "",
        "export interface Holder { a: 42; b: -1; c: 1.5; d: 1 | 2; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(p["a"], json!({"type": "number", "enum": [42]}));
    assert_eq!(p["b"], json!({"type": "number", "enum": [-1]}));
    assert_eq!(p["c"], json!({"type": "number", "enum": [1.5]}));
    assert_eq!(p["d"], json!({"type": "number", "enum": [1, 2]}));
}

#[test]
fn numeric_property_keys_are_kept() {
    let [iface, class, lit] = lower_all(
        "",
        "export interface Pair { 0: string; 1?: number; }\n\
         export class Grid { 0: string; }\n\
         export type Cell = { 2: boolean };",
        &["Pair", "Grid", "Cell"],
    )
    .try_into()
    .unwrap();
    assert_eq!(prop_names(&iface), ["0", "1"]);
    assert_eq!(required_names(&iface), ["0"]);
    assert_eq!(prop_names(&class), ["0"]);
    assert_eq!(prop_names(&lit), ["2"]);
}

#[test]
fn numeric_keys_use_javascript_spelling() {
    let [grid] = lower_all(
        "",
        "export interface Grid { 9007199254740992: string; 1e21: string; 1.5: string; 0x10: string; }",
        &["Grid"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        prop_names(&grid),
        ["9007199254740992", "1e+21", "1.5", "16"]
    );
}

#[test]
fn collections_of_never_or_undefined_emit_valid_schemas() {
    let [holder] = lower_all(
        "",
        "export interface Holder {\n\
           a: Set<never>; b: Set<undefined>; c: Map<string, never>; d: ReadonlyMap<string, void>;\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(p["a"]["items"], json!({"not": {}}));
    assert_eq!(p["b"]["items"], json!({}));
    assert_eq!(p["c"]["additionalProperties"], json!({"not": {}}));
    assert_eq!(p["d"]["additionalProperties"], json!({}));
}

#[test]
fn numeric_keys_follow_ecmascript_number_to_string() {
    for (n, key) in [
        (1e-7, "1e-7"),
        (1e-6, "0.000001"),
        (1000000000000000100.0, "1000000000000000100"),
        (1e21, "1e+21"),
        (123e-20, "1.23e-18"),
        (-0.5, "-0.5"),
        (100.0, "100"),
    ] {
        assert_eq!(js_number_key(n), key, "{n}");
    }
}

#[test]
fn never_undefined_and_void_emit_no_null_schema() {
    let (schema, schemas) = lower_component(
        "export type Missing = undefined;\n\
         export type Nothing = never;\n\
         export type NoContent = void;\n\
         export type Identity<T> = T;",
        "import { Missing, Nothing, NoContent, Identity } from './dto';\n\
         export interface Holder {\n\
           missing?: undefined; nothing?: never;\n\
           aliasMissing?: Missing; aliasNever?: Nothing; aliasVoid?: NoContent;\n\
           nevers: never[]; missings: Missing[]; voids: void[];\n\
           pair: [string, undefined];\n\
           openRest: [string, ...Missing[]]; closedRest: [string, ...Nothing[]];\n\
           byKey: Record<string, never>; maybeByKey: Record<string, undefined>;\n\
           identityVoid?: Identity<void>; identityNever?: Identity<never>;\n\
           maybe: string | Missing; never: string | Nothing;\n\
         }",
        "Holder",
    );
    assert_eq!(schema, json!({"$ref": "#/components/schemas/Holder"}));
    assert_eq!(schemas.keys().collect::<Vec<_>>(), ["Holder"]);
    assert!(!serde_json::to_string(&schemas).unwrap().contains("null"));
    let p = &schemas["Holder"]["properties"];
    let never = json!({"not": {}});
    for (key, expected) in [
        ("missing", json!({})),
        ("nothing", never.clone()),
        ("aliasMissing", json!({})),
        ("aliasNever", never.clone()),
        ("aliasVoid", json!({})),
        ("identityVoid", json!({})),
        ("identityNever", never.clone()),
        ("maybe", json!({"type": "string"})),
        ("never", json!({"type": "string"})),
    ] {
        assert_eq!(p[key], expected, "{key}");
    }
    assert_eq!(p["nevers"]["items"], never);
    assert_eq!(p["missings"]["items"], json!({}));
    assert_eq!(p["voids"]["items"], json!({}));
    assert_eq!(p["pair"]["prefixItems"], json!([{"type": "string"}, {}]));
    assert_eq!(p["openRest"]["items"], json!({}));
    assert_eq!(p["closedRest"]["items"], json!(false));
    assert_eq!(p["byKey"]["additionalProperties"], never);
    assert_eq!(p["maybeByKey"]["additionalProperties"], json!({}));
}

#[test]
fn parenthesized_never_is_never() {
    let [holder] = lower_all(
        "",
        "export interface Holder {\n\
           a: Set<(never)>; b: Map<string, (never)>;\n\
           c: [string, ...(never)[]]; d: [string, ...Array<(never)>];\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(p["a"]["items"], json!({"not": {}}));
    assert_eq!(p["b"]["additionalProperties"], json!({"not": {}}));
    assert_eq!(p["c"]["items"], json!(false));
    assert_eq!(p["d"]["items"], json!(false));
}

#[test]
fn non_finite_numeric_keys_use_javascript_spelling() {
    assert_eq!(js_number_key(f64::INFINITY), "Infinity");
    assert_eq!(js_number_key(f64::NEG_INFINITY), "-Infinity");
    assert_eq!(js_number_key(f64::NAN), "NaN");
    let [grid] = lower_all(
        "",
        "export interface Grid { 0: string; 1e400: number; }",
        &["Grid"],
    )
    .try_into()
    .unwrap();
    assert_eq!(prop_names(&grid), ["0", "Infinity"]);
}
