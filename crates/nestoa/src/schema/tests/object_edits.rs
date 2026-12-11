//! Tests of property-set edits: Partial, Pick, Omit, their mapped-type helpers, and flattening.

use super::*;
use crate::schema::edit::merge_keyword;

const BASE_AND_CHILD: &str = "export class Base { id: string; secret: string; }\n\
    export class Child extends Base { extra: string; note?: string; }";

#[test]
fn utility_types_edit_inherited_properties() {
    let [partial, required, omit, pick] = lower_all(
        BASE_AND_CHILD,
        "import { Child } from './dto';\n\
         export type P = Partial<Child>;\n\
         export type R = Required<Child>;\n\
         export type O = Omit<Child, 'secret' | 'note'>;\n\
         export type K = Pick<Child, 'id' | 'note'>;",
        &["P", "R", "O", "K"],
    )
    .try_into()
    .unwrap();
    assert_eq!(prop_names(&partial), ["id", "secret", "extra", "note"]);
    assert!(required_names(&partial).is_empty());
    assert_eq!(required_names(&required), ["id", "secret", "extra", "note"]);
    assert_eq!(prop_names(&omit), ["id", "extra"]);
    assert_eq!(required_names(&omit), ["id", "extra"]);
    assert_eq!(prop_names(&pick), ["id", "note"]);
    assert_eq!(required_names(&pick), ["id"]);
}

#[test]
fn mapped_type_helpers_lower_like_their_utility_types() {
    let schemas = lower_all(
        BASE_AND_CHILD,
        "import { PartialType, OmitType, PickType, IntersectionType } from '@nestjs/swagger';\n\
         import { Base, Child } from './dto';\n\
         class Extra { tag: string; }\n\
         export class U extends PartialType(Child) {}\n\
         export class O extends OmitType(Child, ['secret'] as const) {}\n\
         export class K extends PickType(Child, ['extra']) {}\n\
         export class N extends PartialType(OmitType(Child, ['secret'])) {}\n\
         export class I extends IntersectionType(Base, Extra) {}",
        &["U", "O", "K", "N", "I"],
    );
    let parent = |s: &Value| s["allOf"][0].clone();
    let [update, omit, pick, nested, intersection] =
        <[Value; 5]>::try_from(schemas.iter().map(parent).collect::<Vec<_>>()).unwrap();
    assert_eq!(prop_names(&update), ["id", "secret", "extra", "note"]);
    assert!(required_names(&update).is_empty());
    assert_eq!(prop_names(&omit), ["id", "extra", "note"]);
    assert_eq!(required_names(&omit), ["id", "extra"]);
    assert_eq!(prop_names(&pick), ["extra"]);
    assert_eq!(prop_names(&nested), ["id", "extra", "note"]);
    assert!(required_names(&nested).is_empty());
    let parts = intersection["allOf"]
        .as_array()
        .expect("allOf of both classes");
    assert_eq!(parts.len(), 2);
}

#[test]
fn flattening_declines_branches_with_dictionary_keywords() {
    let [records, mixed] = lower_all(
        "export class Base { id: string; }",
        "export type R = Partial<Record<string, string> & Record<string, number>>;\n\
         export type M = Partial<Record<string, string> & { count: number }>;",
        &["R", "M"],
    )
    .try_into()
    .unwrap();
    // Hoisting `additionalProperties` beside merged properties would stop
    // it from applying to `count`, so both stay intersections.
    assert_eq!(records["allOf"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        mixed,
        json!({ "allOf": [
            { "type": "object", "additionalProperties": { "type": "string" } },
            { "type": "object", "properties": { "count": { "type": "number" } }, "required": ["count"] },
        ] })
    );

    let mut out = Map::new();
    merge_keyword(&mut out, "maxProperties".into(), json!(1)).unwrap();
    assert!(merge_keyword(&mut out, "maxProperties".into(), json!(2)).is_none());
    merge_keyword(&mut out, "description".into(), json!("a")).unwrap();
    merge_keyword(&mut out, "description".into(), json!("b")).unwrap();
    assert_eq!(out["description"], "b");
}

#[test]
fn edit_on_a_component_still_being_lowered_is_deferred() {
    let (project, dir) = project_from(&[(
        "node.ts",
        "export class Node { id: string; name: string; child?: Partial<Node>; }",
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
    let node = ctx.named_type_to_schema(&dir.join("node.ts"), "Node");
    assert_eq!(node, json!({ "$ref": "#/components/schemas/Node" }));
    components.resolve_deferred();
    let child = &components.schemas["Node"]["properties"]["child"];
    assert_eq!(
        *child,
        json!({ "$ref": "#/components/schemas/PartialNode" })
    );
    let partial = &components.schemas["PartialNode"];
    assert_eq!(prop_names(partial), ["id", "name", "child"]);
    assert!(required_names(partial).is_empty());
    assert_eq!(partial["properties"]["child"], *child);
}

#[test]
fn mapped_type_helpers_resolve_through_imports_or_stay_visible() {
    let schemas = lower_all(
        BASE_AND_CHILD,
        "import { PartialType as MakePartial, PickType, IntersectionType } from '@nestjs/mapped-types';\n\
         import * as swagger from '@nestjs/swagger';\n\
         import * as Models from './dto';\n\
         import { Child } from './dto';\n\
         class Extra { tag: string; }\n\
         const KEY = 'id';\n\
         export class Aliased extends MakePartial(Child) {}\n\
         export class Namespaced extends swagger.PickType(Child, ['id']) {}\n\
         export class Qualified extends IntersectionType(Models.Base, Extra) {}\n\
         export class DynamicKeys extends PickType(Child, [KEY]) {}\n\
         export class PartialOperand extends IntersectionType(Child, makeMixin()) {}",
        &[
            "Aliased",
            "Namespaced",
            "Qualified",
            "DynamicKeys",
            "PartialOperand",
        ],
    );
    let parent = |s: &Value| s["allOf"][0].clone();
    let [aliased, namespaced, qualified, dynamic, partial_operand] =
        <[Value; 5]>::try_from(schemas.iter().map(parent).collect::<Vec<_>>()).unwrap();
    assert_eq!(prop_names(&aliased), ["id", "secret", "extra", "note"]);
    assert!(required_names(&aliased).is_empty());
    assert_eq!(prop_names(&namespaced), ["id"]);
    assert_eq!(
        qualified["allOf"][0],
        json!({ "$ref": "#/components/schemas/Base" })
    );
    // Never a partial edit or a silently dropped operand.
    assert_eq!(dynamic, json!({ "x-unresolved": "PickType(…)" }));
    assert_eq!(
        partial_operand,
        json!({ "x-unresolved": "IntersectionType(…)" })
    );
}

#[test]
fn only_nest_mapped_type_helpers_get_their_semantics() {
    let schemas = lower_with(
        &[
            ("dto.ts", BASE_AND_CHILD),
            (
                "barrel.ts",
                "export { PartialType } from '@nestjs/swagger';\n\
                 export * as swagger from '@nestjs/swagger';",
            ),
            (
                "own.ts",
                "export function PickType(base: any, keys: any) { return base; }",
            ),
            ("star.ts", "export * from './barrel';"),
            (
                "alias.ts",
                "import { PartialType } from '@nestjs/swagger';\n\
                 import * as sw from '@nestjs/swagger';\n\
                 export { PartialType as MakePartial, sw as nest };",
            ),
        ],
        "import { PartialType, swagger } from './barrel';\n\
         import { swagger as starred } from './star';\n\
         import { MakePartial, nest } from './alias';\n\
         import { PickType } from './own';\n\
         import { Child } from './dto';\n\
         function OmitType(base: any, keys: any) { return base; }\n\
         export class ViaBarrel extends PartialType(Child) {}\n\
         export class Imported extends PickType(Child, ['id']) {}\n\
         export class Local extends OmitType(Child, ['id']) {}\n\
         export class NamespaceBarrel extends swagger.PickType(Child, ['id']) {}\n\
         export class StarBarrel extends starred.PickType(Child, ['id']) {}\n\
         export class LocalAlias extends MakePartial(Child) {}\n\
         export class LocalNamespace extends nest.PickType(Child, ['id']) {}",
        &[
            "ViaBarrel",
            "Imported",
            "Local",
            "NamespaceBarrel",
            "StarBarrel",
            "LocalAlias",
            "LocalNamespace",
        ],
    );
    assert_eq!(prop_names(&schemas[3]["allOf"][0]), ["id"]);
    assert_eq!(prop_names(&schemas[4]["allOf"][0]), ["id"]);
    assert_eq!(required_names(&schemas[5]["allOf"][0]), Vec::<&str>::new());
    assert_eq!(prop_names(&schemas[5]["allOf"][0]).len(), 4);
    assert_eq!(prop_names(&schemas[6]["allOf"][0]), ["id"]);
    assert_eq!(
        prop_names(&schemas[0]["allOf"][0]),
        ["id", "secret", "extra", "note"]
    );
    assert_eq!(
        schemas[1]["allOf"][0],
        json!({ "x-unresolved": "PickType(…)" })
    );
    assert_eq!(
        schemas[2]["allOf"][0],
        json!({ "x-unresolved": "OmitType(…)" })
    );
}

#[test]
fn utility_keys_resolve_aliases_and_never_apply_partially() {
    let [aliased, keyof, mixed] = lower_all(
        BASE_AND_CHILD,
        "import { Child } from './dto';\n\
         type Keys = 'id' | Extra;\n\
         type Extra = 'note';\n\
         export type A = Pick<Child, Keys>;\n\
         export type K = Pick<Child, keyof Child>;\n\
         export type M = Omit<Child, 'id' | keyof Child>;",
        &["A", "K", "M"],
    )
    .try_into()
    .unwrap();
    assert_eq!(prop_names(&aliased), ["id", "note"]);
    assert_eq!(keyof, json!({ "x-unresolved": "Pick<…>" }));
    assert_eq!(mixed, json!({ "x-unresolved": "Omit<…>" }));
}

#[test]
fn flattening_keeps_every_constraint_on_a_shared_property() {
    let [partial] = lower_all(
        "export class Narrow { value: 'x'; }\nexport class Wide { value: string; extra: number; }",
        "import { PartialType, IntersectionType } from '@nestjs/swagger';\n\
         import { Narrow, Wide } from './dto';\n\
         export class P extends PartialType(IntersectionType(Narrow, Wide)) {}",
        &["P"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        partial["allOf"][0]["properties"]["value"],
        json!({ "allOf": [
            { "type": "string", "enum": ["x"] },
            { "type": "string" },
        ] })
    );
}

#[test]
fn utility_types_edit_the_resolvable_part_of_an_unresolved_parent() {
    let [partial, pick, omit] = lower_all(
        "import { External } from '@acme/missing';\n\
         export class Mid extends External { title: string; }\n\
         export class Book extends Mid { pages: number; }",
        "import { Book } from './dto';\n\
         export type A = Partial<Book>;\n\
         export type B = Pick<Book, 'title'>;\n\
         export type C = Omit<Book, 'title'>;",
        &["A", "B", "C"],
    )
    .try_into()
    .unwrap();
    let unresolved = json!({"x-unresolved": "External"});
    assert_eq!(partial["allOf"][0], unresolved, "got {partial}");
    assert_eq!(prop_names(&partial["allOf"][1]), ["title", "pages"]);
    assert!(
        partial["allOf"][1].get("required").is_none(),
        "got {partial}"
    );
    assert_eq!(pick["allOf"][0], unresolved);
    assert_eq!(prop_names(&pick["allOf"][1]), ["title"]);
    assert_eq!(required_names(&pick["allOf"][1]), ["title"]);
    assert_eq!(prop_names(&omit["allOf"][1]), ["pages"]);
    assert_eq!(required_names(&omit["allOf"][1]), ["pages"]);
}

#[test]
fn editing_past_an_unresolved_parent_keeps_the_annotations() {
    let [pick] = lower_all(
        "import { External } from '@acme/missing';\n\
         /**\n * Book metadata.\n * @deprecated\n */\n\
         export class Book extends External { title: string; pages: number; }",
        "import { Book } from './dto';\nexport type P = Pick<Book, 'title'>;",
        &["P"],
    )
    .try_into()
    .unwrap();
    assert_eq!(pick["description"], json!("Book metadata."), "got {pick}");
    assert_eq!(pick["deprecated"], json!(true));
    assert_eq!(prop_names(&pick["allOf"][1]), ["title"]);
}

#[test]
fn exclude_in_both_directions_hides_the_property() {
    let [user] = lower_all(
        "",
        "export class User {\n\
           @Exclude({ toClassOnly: true, toPlainOnly: true }) secret: string;\n\
           @Exclude({ toClassOnly: true }) input: string;\n\
         }",
        &["User"],
    )
    .try_into()
    .unwrap();
    assert_eq!(prop_names(&user), ["input"]);
}
