//! Tests of type operators, Exclude/Extract, NonNullable, Record, Awaited and passthrough wrappers.

use super::*;

#[test]
fn type_operators_and_indexed_access_are_lowered() {
    let [shapes] = lower_all(
        "export enum Level { Low = 'low', High = 'high' }\n\
         export class Base { id: string; count?: number; }",
        "import { Base, Level } from './dto';\n\
         export class Shapes {\n\
           list: readonly string[];\n\
           level: keyof typeof Level;\n\
           id: Base['id'];\n\
           pair: [string, number?];\n\
         }",
        &["Shapes"],
    )
    .try_into()
    .unwrap();
    let p = &shapes["properties"];
    assert_eq!(
        p["list"],
        json!({ "type": "array", "items": { "type": "string" } })
    );
    assert_eq!(
        p["level"],
        json!({ "type": "string", "enum": ["Low", "High"] })
    );
    assert_eq!(p["id"], json!({ "type": "string" }));
    assert_eq!(p["pair"]["prefixItems"][1], json!({ "type": "number" }));
}

#[test]
fn unsupported_type_forms_stay_visible() {
    let main = "const config = { a: 1 };\n\
         const widened: Record<string, number> = { a: 1 };\n\
         export class Dict { [k: string]: number; }\n\
         export class Gaps {\n\
           mapped: { [K in 'a']: K };\n\
           cond: string extends number ? 1 : 2;\n\
           query: typeof config;\n\
           keys: keyof typeof widened;\n\
           dict: keyof Dict;\n\
           missing: Dict['nope'];\n\
           tpl: `v${number}`;\n\
         }";
    let (project, dir) = project_from(&[("main.ts", main)]);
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
    let file = dir.join("main.ts");
    let (decl_file, sym) = project.resolve(&file, "Gaps").unwrap();
    let p = ctx.symbol_to_schema(&decl_file, &sym)["properties"].clone();
    let unresolved = |k: &str| p[k]["x-unresolved"].clone();
    assert_eq!(unresolved("mapped"), json!("{ [K in 'a']: K }"));
    assert_eq!(unresolved("cond"), json!("string extends number ? 1 : 2"));
    assert_eq!(unresolved("query"), json!("typeof config"));
    assert_eq!(unresolved("keys"), json!("keyof typeof widened"));
    assert_eq!(unresolved("missing"), json!("Dict['nope']"));
    assert_eq!(
        p["tpl"],
        json!({ "type": "string", "x-unresolved": "`v${number}`" })
    );
    // An index signature is not a property, so the class's keys are unknown
    // even though its `properties` is empty.
    assert_eq!(unresolved("dict"), json!("keyof Dict"));
}

#[test]
fn keyof_typeof_const_object_lists_its_keys() {
    let schemas = lower_all(
        "export enum Fiction { NOVEL = 'NOVEL', POEM = 'POEM' }\n\
         export enum Rank { FIRST, SECOND }\n\
         export const Colour = { BLACK: 'black', GINGER: 'ginger' } as const;",
        "import { Colour, Fiction, Rank } from './dto';\n\
         enum NonFiction { ESSAY = 'ESSAY', BIOGRAPHY = 'BIOGRAPHY' }\n\
         const Genre = { ...Fiction, ...NonFiction };\n\
         const Coat = { ...Colour, 'tabby-grey': 'grey', WHITE: 'white' } satisfies Record<string, string>;\n\
         const Alias = Coat;\n\
         const BLACK = 'black';\n\
         const Mixed = ({ BLACK, ...Rank, describe() { return ''; }, get size() { return 1; } });\n\
         const Empty = {} as const;\n\
         export type GenreName = keyof typeof Genre;\n\
         export type ColourName = keyof typeof Colour;\n\
         export type CoatName = keyof typeof Alias;\n\
         export type MixedName = keyof typeof Mixed;\n\
         export type EmptyName = keyof typeof Empty;",
        &[
            "GenreName",
            "ColourName",
            "CoatName",
            "MixedName",
            "EmptyName",
        ],
    );
    let expected = [
        json!({ "type": "string", "enum": ["NOVEL", "POEM", "ESSAY", "BIOGRAPHY"] }),
        json!({ "type": "string", "enum": ["BLACK", "GINGER"] }),
        json!({ "type": "string", "enum": ["BLACK", "GINGER", "tabby-grey", "WHITE"] }),
        json!({ "type": "string", "enum": ["BLACK", "FIRST", "SECOND", "describe", "size"] }),
        json!({ "not": {} }),
    ];
    assert_eq!(schemas, expected);
}

#[test]
fn keyof_typeof_const_object_with_unreadable_keys_stays_unresolved() {
    let names = [
        "Computed",
        "Numeric",
        "Called",
        "Annotated",
        "Cast",
        "SpreadAnnotated",
        "Variable",
        "SpreadCast",
        "Scoped",
        "SelfSpread",
    ];
    let schemas = lower_all(
        "export const KEY = 'a';\n\
         export function make() { return { b: 1 }; }",
        "import { KEY, make } from './dto';\n\
         const Computed = { [KEY]: 1, c: 2 };\n\
         const Numeric = { 1: 'one' } as const;\n\
         const Called = { ...make(), c: 2 };\n\
         const Annotated: Record<string, number> = { a: 1 };\n\
         const Cast = { a: 1 } as Record<string, number>;\n\
         const SpreadAnnotated = { ...Annotated };\n\
         let Variable = { a: 1 };\n\
         const Plain = { a: 1 };\n\
         const SpreadCast = { ...(Plain as {}) };\n\
         namespace N { const Plain = { b: 1 }; export const Obj = { ...Plain }; }\n\
         const Scoped = { ...N.Obj };\n\
         const SelfSpread = { a: 1, ...SelfSpread };\n\
         export type Computed = keyof typeof Computed;\n\
         export type Numeric = keyof typeof Numeric;\n\
         export type Called = keyof typeof Called;\n\
         export type Annotated = keyof typeof Annotated;\n\
         export type Cast = keyof typeof Cast;\n\
         export type SpreadAnnotated = keyof typeof SpreadAnnotated;\n\
         export type Variable = keyof typeof Variable;\n\
         export type SpreadCast = keyof typeof SpreadCast;\n\
         export type Scoped = keyof typeof Scoped;\n\
         export type SelfSpread = keyof typeof SelfSpread;",
        &names,
    );
    for (name, schema) in names.iter().zip(schemas) {
        assert_eq!(
            schema,
            json!({ "x-unresolved": format!("keyof typeof {name}") }),
            "{name}"
        );
    }
}

#[test]
fn keyof_typeof_const_object_follows_the_visible_value() {
    let schemas = lower_with(
        &[(
            "dto.ts",
            "export enum Shade { WRONG = 'wrong' }\n\
             export enum Size { WRONG = 'wrong' }",
        )],
        "export * from './dto';\n\
         const Shade = { RIGHT: 1 };\n\
         const Spread = { ...Shade };\n\
         function Size() {}\n\
         const SpreadFunction = { ...Size };\n\
         enum Merged { A = 'a' }\n\
         namespace Merged { export const B = 'b'; }\n\
         const SpreadMerged = { ...Merged };\n\
         export type ShadeName = keyof typeof Spread;\n\
         export type MergedName = keyof typeof Merged;\n\
         export type SpreadMergedName = keyof typeof SpreadMerged;\n\
         export type SpreadFunctionName = keyof typeof SpreadFunction;",
        &[
            "ShadeName",
            "MergedName",
            "SpreadMergedName",
            "SpreadFunctionName",
        ],
    );
    let expected = [
        json!({ "type": "string", "enum": ["RIGHT"] }),
        // A namespace merged into an enum adds its exports to the enum's keys.
        json!({ "x-unresolved": "keyof typeof Merged" }),
        json!({ "x-unresolved": "keyof typeof SpreadMerged" }),
        // A local function shadows the enum too, and has no keys to read.
        json!({ "x-unresolved": "keyof typeof SpreadFunction" }),
    ];
    assert_eq!(schemas, expected);
}

/// Each constant spreads the previous one three times: read once per
/// constant, the keys come at once instead of after 3^20 spreads.
#[test]
fn keyof_typeof_const_object_reads_each_spread_constant_once() {
    let mut main = String::from("const C0 = { a: 1 };\n");
    for i in 1..=20 {
        let p = i - 1;
        main += &format!("const C{i} = {{ ...C{p}, ...C{p}, ...C{p} }};\n");
    }
    main += "export type Keys = keyof typeof C20;";
    let [keys] = lower_all("", &main, &["Keys"]).try_into().unwrap();
    assert_eq!(keys, json!({ "type": "string", "enum": ["a"] }));
}

#[test]
fn exclude_and_extract_filter_union_members() {
    let schemas = lower_all(
        "export enum Status { Ok = 'ok', Invalid = 'invalid', Failed = 'failed' }\n\
         export type Failure = Status.Invalid | Status.Failed;\n\
         export class Item { id: string; }\n\
         export class Other { name: string; }",
        "import { Status, Failure, Item, Other } from './dto';\n\
         export type Letters = Exclude<'a' | 'b' | 'c', 'b'>;\n\
         export type Ok = Exclude<Status, Failure>;\n\
         export type Name = Exclude<string, 'a' | 'b'>;\n\
         export type Failures = Extract<Status, Failure | 'other'>;\n\
         export type Strings = Extract<'a' | 1 | true, string>;\n\
         export type Never = Extract<string, 'a'>;\n\
         export type Present = Exclude<Item | null | undefined, null | undefined>;\n\
         export type Flag = Exclude<boolean | null, false>;\n\
         export type Mixed = Exclude<Item | 'none', string>;\n\
         export type Unknown = Exclude<Item | Other, Item>;\n\
         export type NotObject = Exclude<string | Item, object>;\n\
         export type Symbols = Extract<string | symbol, symbol>;\n\
         export type FromAny = Exclude<any, string>;\n\
         export type Scalars = Exclude<string | number | boolean, boolean>;",
        &[
            "Letters",
            "Ok",
            "Name",
            "Failures",
            "Strings",
            "Never",
            "Present",
            "Flag",
            "Mixed",
            "Unknown",
            "NotObject",
            "Symbols",
            "FromAny",
            "Scalars",
        ],
    );
    let item = json!({ "$ref": "#/components/schemas/Item" });
    let expected = [
        json!({ "type": "string", "enum": ["a", "c"] }),
        json!({ "type": "string", "enum": ["ok"] }),
        json!({ "type": "string" }),
        json!({ "type": "string", "enum": ["invalid", "failed"] }),
        json!({ "type": "string", "enum": ["a"] }),
        json!({ "not": {} }),
        item.clone(),
        json!({ "type": ["boolean", "null"], "enum": [true, null] }),
        item,
        // `Item` and `Other` are both objects: the schemas cannot tell
        // whether one is assignable to the other.
        json!({ "x-unresolved": "Exclude<…>" }),
        // `object`, like `any`, lowers to `{}`: it filters nothing decidably.
        json!({ "x-unresolved": "Exclude<…>" }),
        json!({ "x-unresolved": "Extract<…>" }),
        json!({}),
        json!({ "anyOf": [{ "type": "string" }, { "type": "number" }] }),
    ];
    assert_eq!(schemas.len(), expected.len());
    for (got, want) in schemas.iter().zip(expected) {
        assert_eq!(*got, want);
    }
}

#[test]
fn passthrough_type_lowers_to_first_type_arg() {
    // `PopulatedDoc` is not a project symbol, so without the passthrough
    // config it would surface as `x-unresolved`. Listed in passthrough_types,
    // `PopulatedDoc<Target>` must lower exactly as a bare `Target` would.
    let (project, dir) = project_from(&[
        ("target.ts", "export interface Target { value: string; }"),
        (
            "holder.ts",
            "import { Target } from './target';\nexport interface Holder { field?: PopulatedDoc<Target>; }",
        ),
    ]);
    let passthrough = vec!["PopulatedDoc".to_string()];
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &passthrough,
    };
    let holder_file = dir.join("holder.ts");
    let (decl_file, sym) = project
        .resolve(&holder_file, "Holder")
        .expect("resolve Holder");
    let schema = ctx.symbol_to_schema(&decl_file, &sym);
    assert_eq!(
        schema
            .get("properties")
            .and_then(|p| p.get("field"))
            .and_then(|f| f.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/Target"),
        "PopulatedDoc<Target> should lower to a $ref to Target, got {schema}"
    );
    assert!(ctx.components.schemas.contains_key("Target"));
}

#[test]
fn unconfigured_wrapper_stays_unresolved() {
    // Same shape, but without the passthrough config the unknown wrapper is
    // reported as `x-unresolved` rather than silently unwrapped.
    let (project, dir) = project_from(&[
        ("target.ts", "export interface Target { value: string; }"),
        (
            "holder.ts",
            "import { Target } from './target';\nexport interface Holder { field?: PopulatedDoc<Target>; }",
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
    let holder_file = dir.join("holder.ts");
    let (decl_file, sym) = project
        .resolve(&holder_file, "Holder")
        .expect("resolve Holder");
    let schema = ctx.symbol_to_schema(&decl_file, &sym);
    assert_eq!(
        schema
            .get("properties")
            .and_then(|p| p.get("field"))
            .and_then(|f| f.get("x-unresolved"))
            .and_then(|v| v.as_str()),
        Some("PopulatedDoc"),
    );
}

#[test]
fn non_nullable_strips_null() {
    let [holder] = lower_all(
        "export type MaybeTitle = string | null;",
        "import { MaybeTitle } from './dto';\n\
         export interface Holder {\n\
           a: NonNullable<string | null>;\n\
           b: NonNullable<'x' | 'y' | null>;\n\
           c: NonNullable<Holder | null>;\n\
           d: NonNullable<MaybeTitle>;\n\
           e: NonNullable<string | number | null>;\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(p["a"], json!({"type": "string"}));
    assert_eq!(p["b"], json!({"type": "string", "enum": ["x", "y"]}));
    assert_eq!(p["c"], json!({"$ref": "#/components/schemas/Holder"}));
    assert_eq!(p["d"], json!({"type": "string"}));
    assert_eq!(
        p["e"],
        json!({"anyOf": [{"type": "string"}, {"type": "number"}]})
    );
}

#[test]
fn record_with_literal_keys_lists_its_properties() {
    let [holder] = lower_all(
        "export type Slot = 'am' | 'pm';",
        "import { Slot } from './dto';\n\
         export interface Holder {\n\
           a: Record<'x' | 'y', number>;\n\
           b: Partial<Record<Slot, string>>;\n\
           c: Record<string, number>;\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(
        p["a"],
        json!({
            "type": "object",
            "properties": {"x": {"type": "number"}, "y": {"type": "number"}},
            "required": ["x", "y"]
        })
    );
    assert_eq!(
        p["b"],
        json!({
            "type": "object",
            "properties": {"am": {"type": "string"}, "pm": {"type": "string"}}
        })
    );
    assert_eq!(
        p["c"],
        json!({"type": "object", "additionalProperties": {"type": "number"}})
    );
}

#[test]
fn awaited_set_and_map_are_lowered() {
    let [holder] = lower_all(
        "",
        "export interface Holder {\n\
           a: Awaited<Promise<string>>;\n\
           b: Set<number>;\n\
           c: ReadonlySet<string>;\n\
           d: Map<string, boolean>;\n\
           e: ReadonlyMap<string, number>;\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(p["a"], json!({"type": "string"}));
    assert_eq!(
        p["b"],
        json!({"type": "array", "items": {"type": "number"}, "uniqueItems": true})
    );
    assert_eq!(p["c"]["uniqueItems"], json!(true));
    assert_eq!(
        p["d"],
        json!({"type": "object", "additionalProperties": {"type": "boolean"}})
    );
    assert_eq!(p["e"]["additionalProperties"], json!({"type": "number"}));
}

#[test]
fn record_keys_are_deduplicated() {
    let [holder] = lower_all(
        "export type A = 'a' | 'b';\nexport type B = 'b' | 'c';",
        "import { A, B } from './dto';\n\
         export interface Holder { r: Record<A | B, number>; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        holder["properties"]["r"]["required"],
        json!(["a", "b", "c"])
    );
}

#[test]
fn non_nullable_strips_null_inside_union_branches() {
    let [holder] = lower_all(
        "export type Maybe = string | null;",
        "import { Maybe } from './dto';\n\
         export interface Holder { r: NonNullable<Maybe | number>; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        holder["properties"]["r"],
        json!({"anyOf": [{"type": "string"}, {"type": "number"}]})
    );
}

#[test]
fn non_nullable_strips_null_inside_intersections() {
    let [holder] = lower_all(
        "",
        "export interface Holder {\n\
           a: NonNullable<(string | null) & ('x' | null)>;\n\
           b: NonNullable<string & null>;\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(
        p["a"],
        json!({"allOf": [{"type": "string"}, {"type": "string", "enum": ["x"]}]})
    );
    assert_eq!(p["b"], json!({"allOf": [{"type": "string"}, {"not": {}}]}));
}
