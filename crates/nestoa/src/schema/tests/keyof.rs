//! Tests of `keyof typeof` a constant object literal.

use super::*;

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
             export enum Size { WRONG = 'wrong' }\n\
             export const Tone = { WRONG: 1 };\n\
             export const Bag = { WRONG: 1 };",
        )],
        "export * from './dto';\n\
         import * as Bag from './dto';\n\
         const Shade = { RIGHT: 1 };\n\
         const Spread = { ...Shade };\n\
         function Size() {}\n\
         const SpreadFunction = { ...Size };\n\
         let Tone = { RIGHT: 1 };\n\
         const SpreadLet = { ...Tone };\n\
         const SpreadModule = { ...Bag };\n\
         enum Merged { A = 'a' }\n\
         namespace Merged { export const B = 'b'; }\n\
         const SpreadMerged = { ...Merged };\n\
         export type ShadeName = keyof typeof Spread;\n\
         export type MergedName = keyof typeof Merged;\n\
         export type SpreadMergedName = keyof typeof SpreadMerged;\n\
         export type SpreadFunctionName = keyof typeof SpreadFunction;\n\
         export type SpreadLetName = keyof typeof SpreadLet;\n\
         export type SpreadModuleName = keyof typeof SpreadModule;",
        &[
            "ShadeName",
            "MergedName",
            "SpreadMergedName",
            "SpreadFunctionName",
            "SpreadLetName",
            "SpreadModuleName",
        ],
    );
    let expected = [
        json!({ "type": "string", "enum": ["RIGHT"] }),
        // A namespace merged into an enum adds its exports to the enum's keys.
        json!({ "x-unresolved": "keyof typeof Merged" }),
        json!({ "x-unresolved": "keyof typeof SpreadMerged" }),
        // A local function shadows the enum too, and has no keys to read.
        json!({ "x-unresolved": "keyof typeof SpreadFunction" }),
        // So does a local `let`, and `export *` binds no name in the file.
        json!({ "x-unresolved": "keyof typeof SpreadLet" }),
        // A namespace import is the module, not its `Bag` export.
        json!({ "x-unresolved": "keyof typeof SpreadModule" }),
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
