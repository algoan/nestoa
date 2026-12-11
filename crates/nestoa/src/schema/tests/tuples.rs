//! Tests of tuples and their rest elements.

use super::*;

#[test]
fn tuple_rest_element_becomes_the_open_items() {
    let [holder] = lower_all(
        "",
        "export interface Holder {\n\
           a: [string, ...number[]];\n\
           b: [string, ...Array<boolean>];\n\
           c: [...string[], number];\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(
        p["a"],
        json!({"type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "number"}})
    );
    assert_eq!(p["b"]["items"], json!({"type": "boolean"}));
    assert_eq!(
        p["c"],
        json!({"type": "array", "items": {}, "x-unresolved": "[...string[], number]"})
    );
}

#[test]
fn tuple_rest_operands_resolve_through_aliases_and_spreads() {
    let [holder] = lower_all(
        "export type Tail = number[];",
        "import { Tail } from './dto';\n\
         export interface Holder {\n\
           a: [string, ...Tail];\n\
           b: [string, ...[number, boolean]];\n\
           c: [string, ...Missing];\n\
           d: [...number[]];\n\
           e: [];\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(p["a"]["items"], json!({"type": "number"}));
    assert_eq!(
        p["b"],
        json!({
            "type": "array",
            "prefixItems": [{"type": "string"}, {"type": "number"}, {"type": "boolean"}],
            "items": false
        })
    );
    assert_eq!(p["c"]["items"], json!({"x-unresolved": "Missing"}));
    assert_eq!(
        p["d"],
        json!({"type": "array", "items": {"type": "number"}})
    );
    assert_eq!(p["e"], json!({"type": "array", "items": {}, "maxItems": 0}));
}

#[test]
fn spreading_an_empty_tuple_closes_the_tuple() {
    let [holder] = lower_all(
        "export type Nothing = [];",
        "import { Nothing } from './dto';
             export interface Holder { a: [string, ...[]]; b: [...[]]; c: [string, ...Nothing]; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    let closed = json!({"type": "array", "prefixItems": [{"type": "string"}], "items": false});
    assert_eq!(p["a"], closed);
    assert_eq!(p["b"], json!({"type": "array", "items": {}, "maxItems": 0}));
    assert_eq!(p["c"], closed);
}

#[test]
fn a_rest_operand_that_is_not_an_array_stays_unresolved() {
    let [holder] = lower_all(
        "export type Tail = number[] | string[];",
        "import { Tail } from './dto';\n\
         export interface Holder { row: [boolean, ...Tail]; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        holder["properties"]["row"]["items"],
        json!({"x-unresolved": "Tail"})
    );
}

#[test]
fn a_non_final_rest_tuple_keeps_an_items_schema() {
    let [holder] = lower_all(
        "",
        "export interface Holder { c: [...string[], number]; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let c = &holder["properties"]["c"];
    assert_eq!(
        *c,
        json!({"type": "array", "items": {}, "x-unresolved": "[...string[], number]"})
    );
    let mut down = c.clone();
    crate::dialect::downgrade_to_30(&mut down);
    assert_eq!(down["items"], json!({}));
}

#[test]
fn a_never_rest_closes_the_tuple() {
    let [holder] = lower_all(
        "export type Never = never[];",
        "import { Never } from './dto';\n\
         export interface Holder { a: [string, ...never[]]; b: [string, ...Never]; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let closed = json!({"type": "array", "prefixItems": [{"type": "string"}], "items": false});
    assert_eq!(holder["properties"]["a"], closed);
    assert_eq!(holder["properties"]["b"], closed);
    let mut down = closed.clone();
    crate::dialect::downgrade_to_30(&mut down);
    assert_eq!(
        down,
        json!({"type": "array", "items": {"type": "string"}, "maxItems": 1})
    );
}

#[test]
fn an_undefined_rest_keeps_the_tuple_open() {
    let [holder] = lower_all(
        "",
        "export interface Holder { a: [string, ...undefined[]]; b: [string, ...void[]]; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    for f in ["a", "b"] {
        assert_eq!(holder["properties"][f]["items"], json!({}), "{f}: {holder}");
    }
}

#[test]
fn labelled_rest_elements_are_rests() {
    let [holder] = lower_all(
        "",
        "export interface Holder {\n\
           a: [head: string, ...tail: number[]];\n\
           b: [...init: string[], last: number];\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    let p = &holder["properties"];
    assert_eq!(
        p["a"],
        json!({"type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "number"}})
    );
    assert_eq!(p["b"]["items"], json!({}));
    assert!(p["b"].get("x-unresolved").is_some(), "got {}", p["b"]);
}

#[test]
fn spreading_an_unresolved_tuple_keeps_only_its_marker() {
    let [holder] = lower_all(
        "export type Tail = [...string[], number];",
        "import { Tail } from './dto';\n\
         export interface Holder { row: [boolean, ...Tail]; }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        holder["properties"]["row"]["items"],
        json!({"x-unresolved": "[...string[], number]"})
    );
}
