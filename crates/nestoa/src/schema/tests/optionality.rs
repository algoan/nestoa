//! Tests of properties made optional by a type admitting undefined.

use super::*;

#[test]
fn a_union_with_undefined_makes_a_property_optional() {
    let [class, iface, alias] = lower_all(
        "",
        "export class Book { a: string | undefined; b: (number | void); c: string; }\n\
         export interface Author { a: string | undefined; c: string; }\n\
         export type Order = { a: undefined | string; c: string };",
        &["Book", "Author", "Order"],
    )
    .try_into()
    .unwrap();
    assert_eq!(required_names(&class), ["c"]);
    assert_eq!(class["properties"]["a"], json!({"type": "string"}));
    assert_eq!(required_names(&iface), ["c"]);
    assert_eq!(required_names(&alias), ["c"]);
}

#[test]
fn an_alias_admitting_undefined_makes_a_property_optional() {
    let [book, author] = lower_all(
        "export type Maybe = string | undefined;\n\
         export type Opt<T> = T | undefined;\n\
         export type Loop = Loop | string;",
        "import { Maybe, Opt, Loop } from './dto';\n\
         export interface Book { title: Maybe; pages: Opt<number>; loop: Loop; isbn: string; }\n\
         export class Author { name: Maybe; }",
        &["Book", "Author"],
    )
    .try_into()
    .unwrap();
    assert_eq!(required_names(&book), ["loop", "isbn"]);
    assert!(author.get("required").is_none(), "got {author}");
}

#[test]
fn a_namespace_qualified_alias_admitting_undefined_is_optional() {
    let [book] = lower_with(
        &[("types.ts", "export type Maybe = string | undefined;")],
        "import * as Types from './types';\n\
         export interface Book { title: Types.Maybe; isbn: string; }",
        &["Book"],
    )
    .try_into()
    .unwrap();
    assert_eq!(required_names(&book), ["isbn"]);
}

#[test]
fn a_record_value_admitting_undefined_leaves_its_keys_optional() {
    let [holder] = lower_all(
        "",
        "export interface Holder { r: Record<'a' | 'b', string | undefined>; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let r = &holder["properties"]["r"];
    assert_eq!(prop_names(r), ["a", "b"]);
    assert!(r.get("required").is_none(), "got {r}");
}

#[test]
fn a_bound_type_parameter_admitting_undefined_is_optional() {
    let (project, dir) = project_from(&[(
        "dto.ts",
        "export type Bound = string | undefined;\n\
         export interface Wrap<T> { first: T; count: number; }",
    )]);
    let file = dir.join("dto.ts");
    let (_, Symbol::TypeAlias(bound)) = project.resolve(&file, "Bound").unwrap() else {
        panic!("Bound is an alias");
    };
    let env: TypeEnv = HashMap::from([(
        "T".to_string(),
        TypeBinding {
            origin_file: file.clone(),
            ty: (*bound.type_ann).clone(),
            resolved: None,
            admits_undefined: None,
            awaited_admits_undefined: None,
            scope: None,
        },
    )]);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: Some(env),
        inline_generics: true,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let (decl_file, sym) = project.resolve(&file, "Wrap").unwrap();
    let wrap = ctx.symbol_to_schema(&decl_file, &sym);
    assert_eq!(wrap["properties"]["first"], json!({"type": "string"}));
    assert_eq!(required_names(&wrap), ["count"]);
}

#[test]
fn a_nested_binding_keeps_the_callers_optionality() {
    let (outer, _) = lower_under_env(
        "export type Bound = string | undefined;\n\
         export interface Envelope<T> { value: T; tag: string; }\n\
         export interface Outer<T> { e: Envelope<T>; }",
        "Outer",
    );
    assert_eq!(
        required_names(&outer["properties"]["e"]),
        ["tag"],
        "got {outer}"
    );
}

#[test]
fn instantiations_differing_only_in_optionality_are_distinct() {
    for order in [["a", "b"], ["b", "a"]] {
        let fields = order.map(|f| match f {
            "a" => "a: Box<string>;",
            _ => "b: Box<string | undefined>;",
        });
        let (out, schemas) = lower_under_env(
            &format!(
                "export interface Box<T> {{ value: T; next?: Box<T>; }}\n\
                 export interface Out {{ {} {} }}",
                fields[0], fields[1]
            ),
            "Out",
        );
        let component = |p: &str| {
            let name = out["properties"][p]["$ref"]
                .as_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap();
            schemas[name].clone()
        };
        assert_eq!(
            required_names(&component("a")),
            ["value"],
            "order {order:?}: {out}"
        );
        assert!(
            component("b").get("required").is_none(),
            "order {order:?}: {out}"
        );
    }
}

#[test]
fn awaited_admitting_undefined_is_optional() {
    let [holder] = lower_all(
        "",
        "export interface Holder { value: Awaited<string | undefined>; id: string; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(required_names(&holder), ["id"]);
}

#[test]
fn awaited_promises_and_readonly_keep_optionality() {
    let [holder] = lower_all(
        "",
        "export interface Holder {\n\
           a: Awaited<Promise<string | undefined>>;\n\
           b: Readonly<string | undefined>;\n\
           c: Promise<string | undefined>;\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(required_names(&holder), ["c"]);
}

#[test]
fn an_asserted_initialiser_admitting_undefined_is_optional() {
    let [book] = lower_all(
        "",
        "export class Book {\n\
           title = undefined as string | undefined;\n\
           subtitle = (undefined as string | undefined);\n\
           isbn = '';\n\
           constructor(public note = undefined as string | undefined) {}\n\
         }",
        &["Book"],
    )
    .try_into()
    .unwrap();
    assert_eq!(required_names(&book), ["isbn"]);
}

#[test]
fn awaited_follows_promise_aliases() {
    let [holder] = lower_all(
        "export type Pending = Promise<string | undefined>;",
        "import { Pending } from './dto';\n\
         export interface Holder { value: Awaited<Pending>; plain: Pending; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(required_names(&holder), ["plain"]);
}

#[test]
fn a_passthrough_wrapper_keeps_optionality() {
    let (project, dir) = project_from(&[(
        "dto.ts",
        "export interface Holder { value: Lazy<string | undefined>; id: string; }",
    )]);
    let mut components = ComponentSchemas::default();
    let passthrough = ["Lazy".to_string()];
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &passthrough,
    };
    let (decl_file, sym) = project.resolve(&dir.join("dto.ts"), "Holder").unwrap();
    let holder = ctx.symbol_to_schema(&decl_file, &sym);
    assert_eq!(holder["properties"]["value"], json!({"type": "string"}));
    assert_eq!(required_names(&holder), ["id"]);
}

#[test]
fn an_intersection_admitting_undefined_is_optional() {
    let [holder] = lower_all(
        "",
        "export interface Holder { value: (string | undefined) & ('x' | undefined); id: string & {}; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(required_names(&holder), ["id"]);
}

#[test]
fn unknown_is_neutral_in_an_optional_intersection() {
    let [holder] = lower_all(
        "",
        "export interface Holder { a: (string | undefined) & unknown; b: unknown; c: unknown & unknown; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(required_names(&holder), ["b", "c"]);
}
