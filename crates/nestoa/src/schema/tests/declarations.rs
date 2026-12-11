//! Tests of namespaces, merged and aliased declarations, module specifiers and enums.

use super::*;

#[test]
fn namespace_members_lower_like_top_level_ones() {
    let [holder] = lower_with(
        &[(
            "types.ts",
            "export namespace Types {\n\
               /** The outcome. */\n\
               export interface Result { ok: boolean; }\n\
               export namespace Inner { export enum Status { A = 'a', B = 'b' } }\n\
             }",
        )],
        "import { Types } from './types';\n\
         export interface Holder { result: Types.Result; status: Types.Inner.Status.B; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        holder["properties"]["result"]["$ref"],
        "#/components/schemas/Result"
    );
    assert_eq!(
        holder["properties"]["status"],
        json!({"type": "string", "enum": ["b"]})
    );
}

#[test]
fn interface_declarations_merge() {
    let [merged] = lower_all(
        "",
        "interface Base { id: string; }\n\
         interface Merged { a: string; }\n\
         interface Merged extends Base { b?: number; a: string; }",
        &["Merged"],
    )
    .try_into()
    .unwrap();
    let object = &merged["allOf"][1];
    assert_eq!(prop_names(object), ["a", "b"]);
    assert_eq!(object["required"], json!(["a"]));
    assert_eq!(merged["allOf"][0]["$ref"], "#/components/schemas/Base");
}

#[test]
fn import_aliases_share_the_declaration_component() {
    let [first, second, direct] = lower_with(
        &[
            ("dto.ts", "export class Base { id: string; }"),
            ("other.ts", "export class Base { name: string; }"),
        ],
        "import { Base as First, Base } from './dto';\n\
         import { Base as Second } from './other';\n\
         export type A = First;\n\
         export type B = Second;\n\
         export type C = Base;",
        &["A", "B", "C"],
    )
    .try_into()
    .unwrap();
    // Distinct declarations keep the aliases that tell them apart…
    assert_eq!(first, json!({ "$ref": "#/components/schemas/First" }));
    assert_eq!(second, json!({ "$ref": "#/components/schemas/Second" }));
    // …and a direct reference reuses its declaration's component.
    assert_eq!(direct, first);
}

#[test]
fn enums_follow_typescript_member_values() {
    let [
        level,
        neg,
        strings,
        mixed,
        computed,
        member,
        implicit_member,
    ] = lower_all(
        "export enum Level { A = 1, B, C }\n\
         export enum Neg { A = -1, B }\n\
         export enum S { X = 'x', Y = 'y' }\n\
         export enum Mixed { A = 'a', B = 2 }\n\
         export enum Computed { A = 1 << 1, B }",
        "import { Level, Neg, S, Mixed, Computed } from './dto';\n\
         export type M = Level.C;\n\
         export type U = Computed.B;",
        &["Level", "Neg", "S", "Mixed", "Computed", "M", "U"],
    )
    .try_into()
    .unwrap();
    assert_eq!(level, json!({ "type": "number", "enum": [1, 2, 3] }));
    assert_eq!(neg, json!({ "type": "number", "enum": [-1, 0] }));
    assert_eq!(strings, json!({ "type": "string", "enum": ["x", "y"] }));
    assert_eq!(
        mixed,
        json!({ "type": ["string", "number"], "enum": ["a", 2] })
    );
    assert_eq!(computed, json!({ "type": "number", "enum": [2, 3] }));
    assert_eq!(member, json!({ "type": "number", "enum": [3] }));
    assert_eq!(implicit_member, json!({ "type": "number", "enum": [3] }));
}

#[test]
fn ambient_enum_implicit_members_are_unknown() {
    let [ambient, constant] = lower_all(
        "export declare enum Ambient { A = 1, B }\n\
         export declare const enum Constant { A = 1, B }",
        "export { Ambient, Constant } from './dto';",
        &["Ambient", "Constant"],
    )
    .try_into()
    .unwrap();
    assert_eq!(ambient, json!({ "x-unresolved": "Ambient" }));
    assert_eq!(constant, json!({ "type": "number", "enum": [1, 2] }));
}

#[test]
fn enum_members_sharing_a_value_list_it_once() {
    let [format] = lower_all(
        "export enum Format { HARDCOVER = 'print', PAPERBACK = 'print', EBOOK = 'digital' }",
        "export { Format } from './dto';",
        &["Format"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        format,
        json!({ "type": "string", "enum": ["print", "digital"] })
    );
}

#[test]
fn empty_enum_admits_no_value() {
    let [empty] = lower_all(
        "export enum Empty {}",
        "export { Empty } from './dto';",
        &["Empty"],
    )
    .try_into()
    .unwrap();
    assert_eq!(empty, json!({ "not": {} }));
}

#[test]
fn local_export_aliases_and_namespaces_through_star_barrels_resolve() {
    let [aliased, namespaced] = lower_with(
        &[
            (
                "dto.ts",
                "class Base { id: string; }\nexport { Base as Renamed };",
            ),
            ("enums.ts", "export enum Kind { A = 'a' }"),
            ("ns.ts", "export * as Enums from './enums';"),
            ("barrel.ts", "export * from './ns';"),
        ],
        "import { Renamed } from './dto';\n\
         import { Enums } from './barrel';\n\
         export type A = Renamed;\n\
         export type B = Enums.Kind;",
        &["A", "B"],
    )
    .try_into()
    .unwrap();
    assert_eq!(aliased, json!({ "$ref": "#/components/schemas/Renamed" }));
    assert_eq!(namespaced, json!({ "$ref": "#/components/schemas/Kind" }));
}

#[test]
fn javascript_specifiers_reach_typescript_declarations() {
    let [item, cts_item, dto] = lower_with(
        &[
            (
                "types.d.mts",
                "export declare interface Item { id: string; }",
            ),
            (
                "types.d.cts",
                "export declare interface CtsItem { id: string; }",
            ),
            ("barrel.ts", "export * from './types.mjs';"),
            ("cts-barrel.ts", "export * from './types.cjs';"),
            ("dto.ts", "export class Dto { name: string; }"),
        ],
        "import { Item } from './barrel.js';\n\
         import { CtsItem } from './cts-barrel.js';\n\
         import { Dto } from './dto.js';\n\
         export type A = Item;\n\
         export type C = CtsItem;\n\
         export type B = Dto;",
        &["A", "C", "B"],
    )
    .try_into()
    .unwrap();
    assert_eq!(item, json!({ "$ref": "#/components/schemas/Item" }));
    assert_eq!(cts_item, json!({ "$ref": "#/components/schemas/CtsItem" }));
    assert_eq!(dto, json!({ "$ref": "#/components/schemas/Dto" }));
}

#[test]
fn interface_extends_a_namespace_member_or_stays_visible() {
    let [known, unknown] = lower_with(
        &[("base.ts", "export interface Base { a: string; }")],
        "import * as Models from './base';\n\
         export interface Known extends Models.Base { b: number; }\n\
         export interface Unknown extends Missing.Base { b: number; }",
        &["Known", "Unknown"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        known["allOf"][0],
        json!({ "$ref": "#/components/schemas/Base" })
    );
    assert_eq!(
        unknown["allOf"][0],
        json!({ "x-unresolved": "Missing.Base" })
    );
}

#[test]
fn enum_members_computed_from_siblings_are_evaluated() {
    let [flags, aliases] = lower_all(
        "",
        "export enum Flags { None = 0, A = 1 << 0, B = 1 << 1, AB = A | B, C = Flags.AB + 1, D = ~0 }\n\
         export enum Aliases { First = 'first', Same = First, Next = 3, After }",
        &["Flags", "Aliases"],
    )
    .try_into()
    .unwrap();
    assert_eq!(flags["enum"], json!([0, 1, 2, 3, 4, -1]));
    assert_eq!(aliases["type"], json!(["string", "number"]));
    assert_eq!(aliases["enum"], json!(["first", 3, 4]));
}

#[test]
fn non_finite_enum_members_are_unknown() {
    let [div, overflow] = lower_all(
        "",
        "export enum Div { A = 1 / 0 }\nexport enum Overflow { A = 10 ** 400, B = 0 / 0 }",
        &["Div", "Overflow"],
    )
    .try_into()
    .unwrap();
    assert_eq!(div, json!({"x-unresolved": "Div"}));
    assert_eq!(overflow, json!({"x-unresolved": "Overflow"}));
}

#[test]
fn exponentiation_of_one_by_infinity_follows_javascript() {
    let [e] = lower_all(
        "",
        "export enum E { A = (1 ** (1 / 0)) | 0, B = 2 ** 3 }",
        &["E"],
    )
    .try_into()
    .unwrap();
    assert_eq!(e["enum"], json!([0, 8]));
}

#[test]
fn exponentiation_by_nan_follows_javascript() {
    let [e] = lower_all("", "export enum E { A = 1 ** (0 / 0) }", &["E"])
        .try_into()
        .unwrap();
    assert_eq!(e, json!({"x-unresolved": "E"}));
}

#[test]
fn project_types_shadow_the_new_built_ins() {
    let [holder] = lower_with(
        &[("lib.ts", "export class Set<T> { label: string; }\nexport interface Awaited { value: string; }")],
        "import { Set, Awaited } from './lib';\n\
         export class Map<K, V> { size: number; }\n\
         export interface Holder { a: Set<number>; b: Awaited; c: Map<string, number>; d: Awaited | undefined; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(
        p["a"],
        json!({"$ref": "#/components/schemas/SetNumber"}),
        "got {holder}"
    );
    assert_eq!(p["b"], json!({"$ref": "#/components/schemas/Awaited"}));
    assert_eq!(
        p["c"],
        json!({"$ref": "#/components/schemas/MapStringNumber"})
    );
    assert_eq!(required_names(&holder), ["a", "b", "c"]);
}
