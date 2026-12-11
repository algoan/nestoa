//! Union members, `never`, `undefined`/`void` and nullability.

use indexmap::IndexMap;
use serde_json::{Value, json};
use swc_ecma_ast::TsKeywordTypeKind;

/// `never`: a schema no value satisfies.
pub(super) fn never_schema() -> Value {
    json!({ "not": {} })
}

pub(crate) fn is_never_schema(schema: &Value) -> bool {
    *schema == never_schema()
}

/// `undefined` and `void` lower to a JSON `null` placeholder rather than a
/// schema, so that a union drops them and a response or a body is left out.
/// Where a schema has to be written all the same, they admit anything: an
/// `undefined` property is never sent, and an `undefined` element is sent as
/// `null`.
pub(crate) fn wire_schema(schema: Value) -> Value {
    if schema.is_null() { json!({}) } else { schema }
}

pub(super) fn keyword_schema(k: TsKeywordTypeKind) -> Value {
    use TsKeywordTypeKind::*;
    match k {
        TsStringKeyword => json!({ "type": "string" }),
        TsNumberKeyword => json!({ "type": "number" }),
        TsBooleanKeyword => json!({ "type": "boolean" }),
        TsBigIntKeyword => json!({ "type": "integer", "format": "int64" }),
        TsNullKeyword => json!({ "type": "null" }),
        TsAnyKeyword | TsUnknownKeyword | TsObjectKeyword => json!({}),
        TsVoidKeyword | TsUndefinedKeyword => Value::Null,
        TsNeverKeyword => never_schema(),
        TsSymbolKeyword | TsIntrinsicKeyword => json!({}),
    }
}

/// One member of a lowered union, as `Exclude`/`Extract` compare them.
#[derive(Clone, PartialEq)]
enum Member {
    /// A literal value and its JSON type.
    Lit(&'static str, Value),
    /// A whole primitive type (`string`).
    Prim(String),
    Null,
    /// An unconstrained schema: `any`, `unknown` or `object`, which the
    /// schema cannot tell apart.
    Any,
    /// Anything else, compared by its schema.
    Other(Value),
}

/// Split a lowered schema into its union members, reading enum components
/// through their `$ref` and nested unions through their branches.
fn union_members(
    schemas: &IndexMap<String, Value>,
    schema: &Value,
    out: &mut Vec<Member>,
    depth: usize,
) {
    const MAX_DEPTH: usize = 16;
    // The `void`/`undefined` placeholder and `never` add no member.
    if is_never_schema(schema) {
        return;
    }
    let Value::Object(map) = schema else {
        return;
    };
    if map.is_empty() {
        out.push(Member::Any);
        return;
    }
    if let Some(target) = map
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
        .and_then(|name| schemas.get(name))
        && depth < MAX_DEPTH
    {
        let mut inner = Vec::new();
        union_members(schemas, target, &mut inner, depth + 1);
        match inner.as_slice() {
            [Member::Other(_)] => out.push(Member::Other(schema.clone())),
            _ => out.extend(inner),
        }
        return;
    }
    if let Some(Value::Array(branches)) = map.get("oneOf").or_else(|| map.get("anyOf")) {
        for branch in branches {
            union_members(schemas, branch, out, depth + 1);
        }
        return;
    }
    if let Some(Value::Array(values)) = map.get("enum") {
        out.extend(values.iter().map(|v| match v {
            Value::Null => Member::Null,
            Value::String(_) => Member::Lit("string", v.clone()),
            Value::Bool(_) => Member::Lit("boolean", v.clone()),
            _ => Member::Lit("number", v.clone()),
        }));
        return;
    }
    let types: Option<Vec<&str>> = match map.get("type") {
        Some(Value::String(t)) if map.len() == 1 => Some(vec![t]),
        Some(Value::Array(ts)) if map.len() == 1 => ts.iter().map(Value::as_str).collect(),
        _ => None,
    };
    match types {
        Some(types) => out.extend(types.into_iter().map(|t| match t {
            "null" => Member::Null,
            t => Member::Prim(t.to_string()),
        })),
        None => out.push(Member::Other(schema.clone())),
    }
}

/// Whether union member `m` is assignable to the union `to`, as TypeScript
/// decides it for `Exclude`/`Extract`. `None` when the schemas cannot tell,
/// such as two different object types, or an unresolved one.
fn assignable(m: &Member, to: &[Member]) -> Option<bool> {
    let opaque = |m: &Member| matches!(m, Member::Other(s) if s.get("x-unresolved").is_some());
    if to.contains(&Member::Any) {
        return None;
    }
    if to.contains(m) {
        return Some(true);
    }
    match m {
        Member::Lit(t, _) if to.contains(&Member::Prim(t.to_string())) => Some(true),
        Member::Lit(..) | Member::Prim(_) | Member::Null if to.iter().any(opaque) => None,
        Member::Lit(..) | Member::Prim(_) | Member::Null => Some(false),
        // An object type is never assignable to a primitive or a literal.
        Member::Other(_) if opaque(m) && to.iter().any(|t| *t != Member::Null) => None,
        Member::Other(_) if to.iter().any(|t| matches!(t, Member::Other(_))) => None,
        Member::Other(_) => Some(false),
        Member::Any => None,
    }
}

/// `Exclude<T, U>` (or `Extract<T, U>` when `keep_assignable`): the members of
/// `from` that are not (are) assignable to `filter`. A `from` that loses no
/// member is returned as written, so `Exclude<string, 'a'>` stays `string`.
/// `None` when a member's assignability cannot be decided. An unconstrained
/// `T` is kept by `Exclude`, which can only narrow it.
pub(super) fn filter_union(
    schemas: &IndexMap<String, Value>,
    from: Value,
    filter: &Value,
    keep_assignable: bool,
) -> Option<Value> {
    let mut to = Vec::new();
    union_members(schemas, filter, &mut to, 0);
    let mut members = Vec::new();
    union_members(schemas, &from, &mut members, 0);
    if members.contains(&Member::Any) {
        return (!keep_assignable).then_some(from);
    }
    // `boolean` is `true | false`, so a boolean literal can split it.
    if to.iter().any(|t| matches!(t, Member::Lit("boolean", _))) {
        members = members
            .into_iter()
            .flat_map(|m| match m {
                Member::Prim(t) if t == "boolean" => vec![
                    Member::Lit("boolean", json!(true)),
                    Member::Lit("boolean", json!(false)),
                ],
                m => vec![m],
            })
            .collect();
    }
    let mut kept = Vec::new();
    for m in &members {
        if assignable(m, &to)? == keep_assignable {
            kept.push(m);
        }
    }
    if kept.len() == members.len() {
        return Some(from);
    }
    let mut branches: Vec<Value> = Vec::new();
    let mut nullable = false;
    for m in kept {
        match m {
            Member::Lit(t, v) => match branches
                .iter_mut()
                .find(|b| b.get("type") == Some(&json!(t)) && b.get("enum").is_some())
            {
                Some(b) => b["enum"].as_array_mut()?.push(v.clone()),
                None => branches.push(json!({ "type": t, "enum": [v] })),
            },
            Member::Prim(t) => branches.push(json!({ "type": t })),
            Member::Null => nullable = true,
            Member::Other(s) => branches.push(s.clone()),
            Member::Any => {}
        }
    }
    let schema = match branches.len() {
        0 if nullable => return Some(json!({ "type": "null" })),
        0 => json!({ "not": {} }),
        1 => branches.remove(0),
        _ => json!({ "anyOf": branches }),
    };
    Some(if nullable {
        make_nullable(schema)
    } else {
        schema
    })
}

/// `NonNullable<T>`: `schema` without its `null` member. A `$ref` to a
/// nullable component is inlined, since the component itself must stay as is.
pub(super) fn strip_null(schemas: &IndexMap<String, Value>, schema: Value) -> Value {
    strip_null_at(schemas, schema, 0)
}

fn strip_null_at(schemas: &IndexMap<String, Value>, schema: Value, depth: usize) -> Value {
    const MAX_DEPTH: usize = 16;
    let Value::Object(mut m) = schema else {
        return schema;
    };
    if let Some(target) = m
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
        .and_then(|name| schemas.get(name))
        && depth < MAX_DEPTH
    {
        let stripped = strip_null_at(schemas, target.clone(), depth + 1);
        return if stripped == *target {
            Value::Object(m)
        } else {
            stripped
        };
    }
    match m.get("type").cloned() {
        Some(Value::String(t)) if t == "null" => return json!({ "not": {} }),
        Some(Value::Array(types)) => {
            let kept: Vec<Value> = types
                .into_iter()
                .filter(|t| t.as_str() != Some("null"))
                .collect();
            let kept = match <[Value; 1]>::try_from(kept) {
                Ok([single]) => single,
                Err(kept) => Value::Array(kept),
            };
            m.insert("type".into(), kept);
        }
        _ => {}
    }
    if let Some(Value::Array(values)) = m.get_mut("enum") {
        values.retain(|v| !v.is_null());
    }
    // Every conjunct must admit the value, so each loses its null; a null-only
    // one becomes unsatisfiable rather than being dropped.
    if let Some(Value::Array(conjuncts)) = m.get_mut("allOf") {
        for conjunct in conjuncts.iter_mut() {
            *conjunct = strip_null_at(schemas, conjunct.take(), depth + 1);
        }
    }
    let only_key = m.len() == 1;
    for key in ["anyOf", "oneOf"] {
        let Some(Value::Array(branches)) = m.get_mut(key) else {
            continue;
        };
        branches.retain(|b| b.get("type").and_then(Value::as_str) != Some("null"));
        for branch in branches.iter_mut() {
            *branch = strip_null_at(schemas, branch.take(), depth + 1);
        }
        if branches.len() == 1 && only_key {
            return branches.pop().expect("one branch");
        }
    }
    Value::Object(m)
}

/// Encode "may also be null" the OpenAPI 3.1 way.
///
/// 3.0's `nullable: true` keyword does not exist in 3.1 (whose schemas are
/// JSON Schema 2020-12): a 3.1 consumer ignores it outright, and even under 3.0
/// semantics it only means something next to a `type` keyword — beside a `$ref`
/// or a `oneOf` it was a silent no-op that linters flag (Redocly's
/// `nullable-type-sibling`). So widen the `type` keyword instead, and where
/// there is no type to widen add an explicit `{ "type": "null" }` branch.
pub(super) fn make_nullable(schema: Value) -> Value {
    let Value::Object(mut m) = schema else {
        return schema;
    };
    // Unconstrained (`any`/`unknown`) already admits null; adding a branch to
    // `{}` would only narrow nothing into noise.
    if m.is_empty() {
        return Value::Object(m);
    }
    // An `enum` constrains the value list independently of `type`, so `null`
    // has to be listed there too.
    if let Some(Value::Array(values)) = m.get_mut("enum")
        && !values.iter().any(Value::is_null)
    {
        values.push(Value::Null);
    }
    match m.get("type").cloned() {
        Some(Value::String(t)) => {
            m.insert("type".into(), json!([t, "null"]));
            return Value::Object(m);
        }
        Some(Value::Array(mut types)) => {
            if !types.iter().any(|t| t.as_str() == Some("null")) {
                types.push(Value::String("null".into()));
            }
            m.insert("type".into(), Value::Array(types));
            return Value::Object(m);
        }
        _ => {}
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(Value::Array(branches)) = m.get_mut(key) {
            if !branches
                .iter()
                .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("null"))
            {
                branches.push(json!({ "type": "null" }));
            }
            return Value::Object(m);
        }
    }
    // `$ref`, `allOf`, `x-unresolved`: no type keyword of our own to widen.
    json!({ "anyOf": [Value::Object(m), { "type": "null" }] })
}
