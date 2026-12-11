//! Tests of default type arguments and the cycles they close.

use super::*;

#[test]
fn missing_type_arguments_take_their_defaults() {
    let (_, schemas) = lower_component(
        "",
        "export interface Tagged<T = string, U = T[]> { one: T; many: U; }\n\
         export interface Holder { bare: Tagged; some: Tagged<number>; }",
        "Holder",
    );
    assert_eq!(ref_name(&schemas["Holder"], "bare"), "Tagged");
    assert_eq!(ref_name(&schemas["Holder"], "some"), "TaggedNumber");
    assert_eq!(
        schemas["Tagged"]["properties"]["many"],
        json!({"type": "array", "items": {"type": "string"}})
    );
    assert_eq!(
        schemas["TaggedNumber"]["properties"],
        json!({
            "one": {"type": "number"},
            "many": {"type": "array", "items": {"type": "number"}},
        })
    );
}

#[test]
fn mutually_recursive_defaults_terminate() {
    let (_, schemas) = lower_component(
        "",
        "export interface First<T = Second> { next: T; }\n\
         export interface Second<U = First> { back: U; }\n\
         export interface Holder { first: First; }",
        "Holder",
    );
    let first = &schemas[&ref_name(&schemas["Holder"], "first")];
    let second = &schemas[&ref_name(first, "next")];
    assert!(
        second["properties"]["back"].get("$ref").is_some(),
        "got {schemas:?}"
    );
}

#[test]
fn a_default_instantiating_its_own_declaration_is_expanded() {
    let (_, schemas) = lower_component(
        "",
        "export interface Pair<T = Pair<string>, U = number> { first: T; second: U; }\n\
         export interface Holder { pair: Pair; }",
        "Holder",
    );
    let outer = &schemas[&ref_name(&schemas["Holder"], "pair")];
    let inner = &schemas[&ref_name(outer, "first")];
    assert_eq!(
        inner["properties"]["first"],
        json!({"type": "string"}),
        "got {schemas:?}"
    );
    assert_eq!(inner["properties"]["second"], json!({"type": "number"}));
}

#[test]
fn a_default_closing_a_cycle_keeps_the_supplied_arguments() {
    let (_, schemas) = lower_component(
        "",
        "export interface Link<T, U = Node<T>> { value: T; child: U; }\n\
         export interface Node<T> { next: Link<T>; }\n\
         export interface Holder { link: Link<number>; }",
        "Holder",
    );
    let link = ref_name(&schemas["Holder"], "link");
    assert_eq!(
        schemas[&link]["properties"]["value"],
        json!({"type": "number"})
    );
    let node = &schemas[&ref_name(&schemas[&link], "child")];
    assert_eq!(ref_name(node, "next"), link, "got {schemas:?}");
    assert!(!schemas.contains_key("Link"));
}

#[test]
fn chained_alias_defaults_are_lowered_once() {
    let n = 8;
    let mut dto: String = (0..n)
        .map(|k| {
            let params: Vec<String> = (0..n).map(|i| format!("P{i} = A{}", k + 1)).collect();
            format!(
                "export type A{k}<{}> = {{ x: string }};\n",
                params.join(", ")
            )
        })
        .collect();
    dto.push_str(&format!(
        "export type A{n} = {{ x: string }};\nexport interface Holder {{ a: A0; }}"
    ));
    let start = std::time::Instant::now();
    let (_, schemas) = lower_component("", &dto, "Holder");
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(required_names(&schemas["Holder"]), ["a"]);
    let start = std::time::Instant::now();
    let (holder, _) = lower_under_env(&dto, "Holder");
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(
        holder["properties"]["a"]["properties"]["x"],
        json!({"type": "string"})
    );
}

#[test]
fn a_later_default_closing_a_cycle_keeps_the_supplied_arguments() {
    let (_, schemas) = lower_component(
        "",
        "export interface Triple<A, B = number, C = Node<A>> { a: A; b: B; c: C; }\n\
         export interface Node<A> { triple: Triple<A>; }\n\
         export interface Holder { triple: Triple<string>; }",
        "Holder",
    );
    let triple = ref_name(&schemas["Holder"], "triple");
    let node = &schemas[&ref_name(&schemas[&triple], "c")];
    assert_eq!(ref_name(node, "triple"), triple, "got {schemas:?}");
    assert!(!schemas.contains_key("Triple"));
}

#[test]
fn a_default_cycle_through_other_arguments_is_its_own_instance() {
    let (_, schemas) = lower_component(
        "",
        "export interface Link<T, U = Node<T>> { value: T; child: U; }\n\
         export interface Node<T> { next: Link<string>; }\n\
         export interface Holder { link: Link<number>; }",
        "Holder",
    );
    let link = ref_name(&schemas["Holder"], "link");
    let node = &schemas[&ref_name(&schemas[&link], "child")];
    let other = ref_name(node, "next");
    assert_ne!(other, link);
    assert_eq!(
        schemas[&other]["properties"]["value"],
        json!({"type": "string"}),
        "got {schemas:?}"
    );
    assert!(!schemas.contains_key("Link"));
}

#[test]
fn a_merged_interface_declaration_may_add_the_defaults() {
    let (_, schemas) = lower_component(
        "",
        "export interface Tagged<T> { value: T; }\n\
         export interface Tagged<T = string> {}\n\
         export interface Holder { tagged: Tagged; }",
        "Holder",
    );
    let tagged = &schemas[&ref_name(&schemas["Holder"], "tagged")];
    assert_eq!(tagged["properties"]["value"], json!({"type": "string"}));
}

#[test]
fn a_default_growing_its_arguments_terminates() {
    let (_, schemas) = lower_component(
        "export interface Box<T> { value: T; }",
        "import { Box } from './dto';\n\
         export interface Grow<T, U = Grow<Box<T>>> { value: T; next: U; }\n\
         export interface Holder { grow: Grow<string>; }",
        "Holder",
    );
    assert!(schemas.contains_key(&ref_name(&schemas["Holder"], "grow")));
}

#[test]
fn a_merged_interface_declaration_may_add_a_defaulted_parameter() {
    let (_, schemas) = lower_component(
        "",
        "export interface Box<T> { value: T; }\n\
         export interface Box<T, U = string> { extra: U; }\n\
         export interface Holder { omitted: Box<number>; explicit: Box<number, boolean>; }",
        "Holder",
    );
    let instance = |p: &str| schemas[&ref_name(&schemas["Holder"], p)].clone();
    assert_eq!(
        instance("omitted")["properties"]["extra"],
        json!({"type": "string"})
    );
    assert_eq!(
        instance("explicit")["properties"]["extra"],
        json!({"type": "boolean"})
    );
}

#[test]
fn cached_defaults_keep_each_lowering_mode() {
    let dto = "export interface Box<T> { value: T; }\n\
               export interface Envelope<T, U = Box<T>> { data: U; }\n\
               export interface Body { e: Envelope<string>; }\n\
               export interface Out { e: Envelope<string>; }";
    for order in [[false, true], [true, false]] {
        let (project, dir) = project_from(&[("main.ts", dto)]);
        let file = dir.join("main.ts");
        let mut components = ComponentSchemas::default();
        for inline in order {
            let mut ctx = SchemaCtx {
                project: &project,
                components: &mut components,
                type_env: inline.then(TypeEnv::new),
                inline_generics: inline,
                current_owner: None,
                instantiating: Vec::new(),
                passthrough_types: &[],
            };
            let name = if inline { "Out" } else { "Body" };
            let (decl_file, sym) = project.resolve(&file, name).unwrap();
            let schema = ctx.symbol_to_schema(&decl_file, &sym);
            if inline {
                assert_eq!(
                    schema["properties"]["e"]["properties"]["data"]["properties"]["value"],
                    json!({"type": "string"}),
                    "order {order:?}: {schema}"
                );
            }
        }
        let envelope = &components.schemas["EnvelopeString"];
        assert_eq!(
            envelope["properties"]["data"],
            json!({"$ref": "#/components/schemas/BoxString"}),
            "order {order:?}"
        );
    }
}
