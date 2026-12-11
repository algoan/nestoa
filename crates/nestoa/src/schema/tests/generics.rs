//! Tests of generic instantiations and type-parameter bindings.

use super::*;

const GENERICS: &str = "export class Book { title: string; }\n\
     export class Author { name: string; }\n\
     export interface Page<T> { items: T[]; total: number; }\n\
     export interface Box<T> { value: T; }";

#[test]
fn each_instantiation_of_a_generic_is_its_own_component() {
    let (_, schemas) = lower_component(
        GENERICS,
        "import { Author, Book, Box, Page } from './dto';\n\
         export interface Shelf {\n\
           books: Page<Book>; authors: Page<Author>; again: Page<Book>;\n\
           label: Box<string>; tags: Box<number[]>;\n\
         }",
        "Shelf",
    );
    let shelf = &schemas["Shelf"]["properties"];
    assert_eq!(ref_name(&schemas["Shelf"], "books"), "PageBook");
    assert_eq!(ref_name(&schemas["Shelf"], "authors"), "PageAuthor");
    assert_eq!(ref_name(&schemas["Shelf"], "again"), "PageBook");
    assert_eq!(ref_name(&schemas["Shelf"], "label"), "BoxString");
    assert_eq!(
        ref_name(&schemas["Shelf"], "tags"),
        "BoxNumberArray",
        "got {shelf}"
    );
    assert_eq!(
        schemas["PageBook"]["properties"]["items"],
        json!({"type": "array", "items": {"$ref": "#/components/schemas/Book"}})
    );
    assert_eq!(
        schemas["PageAuthor"]["properties"]["items"]["items"],
        json!({"$ref": "#/components/schemas/Author"})
    );
    assert_eq!(
        schemas["BoxString"]["properties"]["value"],
        json!({"type": "string"})
    );
    assert!(!schemas.contains_key("Page"));
    assert!(
        !serde_json::to_string(&schemas)
            .unwrap()
            .contains("x-unresolved")
    );
}

#[test]
fn a_class_extending_a_generic_base_binds_its_arguments() {
    let (_, schemas) = lower_component(
        GENERICS,
        "import { Book } from './dto';\n\
         export class Envelope<T> { data: T; }\n\
         export class BookEnvelope extends Envelope<Book> { etag: string; }",
        "BookEnvelope",
    );
    assert_eq!(
        schemas["BookEnvelope"]["allOf"][0],
        json!({"$ref": "#/components/schemas/EnvelopeBook"})
    );
    assert_eq!(
        schemas["EnvelopeBook"]["properties"]["data"],
        json!({"$ref": "#/components/schemas/Book"})
    );
}

#[test]
fn generics_nested_in_an_instantiation_are_instantiated() {
    let (_, schemas) = lower_component(
        GENERICS,
        "import * as dto from './dto';\n\
         export interface Tree<T> { value: dto.Box<T>; children: Tree<T>[]; }\n\
         import { Page as Listing } from './dto';\n\
         export interface Root { tree: Tree<dto.Book>; page: dto.Page<dto.Author>; listing: Listing<dto.Author>; }",
        "Root",
    );
    assert_eq!(ref_name(&schemas["Root"], "tree"), "TreeBook");
    assert_eq!(ref_name(&schemas["Root"], "page"), "PageAuthor");
    assert_eq!(ref_name(&schemas["Root"], "listing"), "PageAuthor");
    assert_eq!(ref_name(&schemas["TreeBook"], "value"), "BoxBook");
    assert_eq!(
        schemas["TreeBook"]["properties"]["children"]["items"],
        json!({"$ref": "#/components/schemas/TreeBook"})
    );
    assert_eq!(
        schemas["BoxBook"]["properties"]["value"],
        json!({"$ref": "#/components/schemas/Book"})
    );
}

#[test]
fn a_generic_referenced_without_arguments_stays_one_component() {
    let (_, schemas) = lower_component(
        GENERICS,
        "import { Page } from './dto';\n\
         export interface Holder { page: Page; }",
        "Holder",
    );
    assert_eq!(ref_name(&schemas["Holder"], "page"), "Page");
    assert_eq!(
        schemas["Page"]["properties"]["items"]["items"],
        json!({"x-unresolved": "T"})
    );
}

#[test]
fn a_shared_component_ignores_the_bindings_it_is_reached_under() {
    let (_, schemas) = lower_component(
        "",
        "export class Item { id: string; }\n\
         export interface Metadata { item: Item; }\n\
         export interface Box<Item> { value: Item; meta: Metadata; }\n\
         export interface Holder { box: Box<number>; meta: Metadata; }",
        "Holder",
    );
    assert_eq!(
        schemas["Metadata"]["properties"]["item"],
        json!({"$ref": "#/components/schemas/Item"})
    );
    assert_eq!(
        schemas["BoxNumber"]["properties"]["value"],
        json!({"type": "number"})
    );
}

#[test]
fn interceptor_output_inlines_instantiations_lowered_elsewhere() {
    let (project, dir) = project_from(&[(
        "main.ts",
        &format!(
            "{GENERICS}\n\
             export interface Tree<T> {{ value: T; children: Tree<T>[]; }}\n\
             export interface Body {{ page: Page<Book>; tree: Tree<Book>; }}\n\
             export interface Out {{ page: Page<Book>; tree: Tree<Book>; }}"
        ),
    )]);
    let file = dir.join("main.ts");
    let mut components = ComponentSchemas::default();
    for (name, inline) in [("Body", false), ("Out", true)] {
        let mut ctx = SchemaCtx {
            project: &project,
            components: &mut components,
            type_env: inline.then(TypeEnv::new),
            inline_generics: inline,
            current_owner: None,
            instantiating: Vec::new(),
            passthrough_types: &[],
        };
        let (decl_file, sym) = project.resolve(&file, name).unwrap();
        let schema = ctx.symbol_to_schema(&decl_file, &sym);
        if inline {
            assert_eq!(
                schema["properties"]["page"]["properties"]["total"],
                json!({"type": "number"})
            );
            assert_eq!(
                schema["properties"]["tree"],
                json!({"$ref": "#/components/schemas/TreeBook"})
            );
        }
    }
}

#[test]
fn a_void_instantiation_is_no_component() {
    let (_, schemas) = lower_component(
        "",
        "export type Identity<T> = T;\n\
         export interface Holder { nothing: Identity<void>; name: Identity<string>; }",
        "Holder",
    );
    assert!(!schemas.contains_key("Identity"), "got {schemas:?}");
    assert!(schemas.values().all(|s| !s.is_null()));
    assert_eq!(ref_name(&schemas["Holder"], "name"), "IdentityString");
}

#[test]
fn a_generic_alias_binds_its_own_parameters_for_optionality() {
    let (_, schemas) = lower_component(
        "",
        "export type Id<T> = T;\n\
         export interface Fixed<T> { value: Id<string>; other: T; }\n\
         export interface Passed<T> { value: Id<T>; tag: string; }\n\
         export interface Holder { fixed: Fixed<string | undefined>; passed: Passed<string | undefined>; }",
        "Holder",
    );
    let instance = |p: &str| {
        let name = ref_name(&schemas["Holder"], p);
        schemas[&name].clone()
    };
    assert_eq!(required_names(&instance("fixed")), ["value"]);
    assert_eq!(required_names(&instance("passed")), ["tag"]);
}

#[test]
fn bound_key_parameters_list_their_keys() {
    let (_, schemas) = lower_component(
        GENERICS,
        "import { Book } from './dto';\n\
         export type Fields<K extends string> = Record<K, string>;\n\
         export type Only<K extends keyof Book> = Pick<Book, K>;\n\
         export interface Holder { fields: Fields<'title' | 'author'>; only: Only<'title'>; }",
        "Holder",
    );
    let instance = |p: &str| schemas[&ref_name(&schemas["Holder"], p)].clone();
    assert_eq!(prop_names(&instance("fields")), ["title", "author"]);
    assert_eq!(required_names(&instance("fields")), ["title", "author"]);
    assert_eq!(prop_names(&instance("only")), ["title"], "got {schemas:?}");
}

#[test]
fn a_plain_alias_ignores_the_bindings_it_is_reached_under_for_optionality() {
    let (_, schemas) = lower_component(
        "",
        "export class Item { id: string; }\n\
         export type Fixed = Item;\n\
         export interface Box<Item> { value: Fixed; other: Item; }\n\
         export interface Holder { box: Box<string | undefined>; }",
        "Holder",
    );
    let instance = &schemas[&ref_name(&schemas["Holder"], "box")];
    assert_eq!(required_names(instance), ["value"]);
}

#[test]
fn awaited_follows_bindings_generic_and_namespace_aliases() {
    let (_, schemas) = lower_component(
        "export type Later = Promise<string | undefined>;",
        "import * as dto from './dto';\n\
         export type Pending<T = string | undefined> = Promise<T>;\n\
         export interface Wait<T> { value: Awaited<T>; tag: string; }\n\
         export interface Holder {\n\
           defaulted: Awaited<Pending>; explicit: Awaited<Pending<number | undefined>>;\n\
           namespaced: Awaited<dto.Later>; wait: Wait<Promise<string | undefined>>; tag: string;\n\
         }",
        "Holder",
    );
    assert_eq!(required_names(&schemas["Holder"]), ["wait", "tag"]);
    let wait = &schemas[&ref_name(&schemas["Holder"], "wait")];
    assert_eq!(required_names(wait), ["tag"]);
}

#[test]
fn named_key_arguments_list_their_keys() {
    let (_, schemas) = lower_component(
        GENERICS,
        "import { Book } from './dto';\n\
         export type Keys = 'title' | 'author';\n\
         export type More = Keys | 'year';\n\
         export type Fields<K extends string> = Record<K, string>;\n\
         export type Without<K extends string> = Omit<Book, K>;\n\
         export interface Holder { fields: Fields<More>; without: Without<Keys>; }",
        "Holder",
    );
    let instance = |p: &str| schemas[&ref_name(&schemas["Holder"], p)].clone();
    assert_eq!(prop_names(&instance("fields")), ["title", "author", "year"]);
    assert_eq!(
        instance("without")["properties"],
        json!({}),
        "got {schemas:?}"
    );
}

#[test]
fn awaited_optionality_follows_forwarded_bindings_and_keys_instances() {
    for order in [["a", "b"], ["b", "a"]] {
        let fields = order.map(|f| match f {
            "a" => "a: Wait<Promise<string>>;",
            _ => "b: Wait<Promise<string | undefined>>;",
        });
        let (_, schemas) = lower_component(
            "",
            &format!(
                "export interface Wait<U> {{ value: Awaited<U>; tag: string; }}\n\
                 export interface Outer<T> {{ inner: Wait<T>; }}\n\
                 export interface Holder {{ {} {} outer: Outer<Promise<string | undefined>>; }}",
                fields[0], fields[1]
            ),
            "Holder",
        );
        let instance = |p: &str| schemas[&ref_name(&schemas["Holder"], p)].clone();
        assert_eq!(
            required_names(&instance("a")),
            ["value", "tag"],
            "order {order:?}"
        );
        assert_eq!(required_names(&instance("b")), ["tag"], "order {order:?}");
        let inner = &schemas[&ref_name(&instance("outer"), "inner")];
        assert_eq!(required_names(inner), ["tag"], "order {order:?}");
    }
}
