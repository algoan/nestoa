//! Names, keys, enum values, `$ref`s and descriptions written into schemas.

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use swc_ecma_ast::{Expr, Lit, TsEntityName};

use crate::jsdoc::JsDoc;
use crate::symbols::EnumValue;

/// A numeric property key as JavaScript spells it once it becomes a string
/// (`0x10` -> `16`, `1e21` -> `1e+21`): ECMAScript's `Number::toString`, built
/// on the shortest round-tripping digits, which Rust's `{:e}` also produces.
pub(super) fn js_number_key(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if n == 0.0 {
        return "0".to_string();
    }
    let sign = if n < 0.0 { "-" } else { "" };
    let sci = format!("{:e}", n.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let k = digits.len() as i64;
    // The decimal point sits after `point` digits: value = 0.digits × 10^point.
    let point = exp.parse::<i64>().unwrap_or(0) + 1;
    let body = if k <= point && point <= 21 {
        format!("{digits}{}", "0".repeat((point - k) as usize))
    } else if 0 < point && point <= 21 {
        let (int, frac) = digits.split_at(point as usize);
        format!("{int}.{frac}")
    } else if -6 < point && point <= 0 {
        format!("0.{}{digits}", "0".repeat(-point as usize))
    } else {
        let (first, rest) = digits.split_at(1);
        let power = point - 1;
        let sign = if power < 0 { '-' } else { '+' };
        let rest = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        format!("{first}{rest}e{sign}{}", power.abs())
    };
    format!("{sign}{body}")
}

/// The name of an interface or type-literal member, `None` for a computed key.
pub(super) fn property_key(key: &Expr) -> Option<String> {
    match key {
        Expr::Ident(i) => Some(i.sym.to_string()),
        Expr::Lit(Lit::Str(s)) => Some(s.value.to_string_lossy().into_owned()),
        Expr::Lit(Lit::Num(n)) => Some(js_number_key(n.value)),
        _ => None,
    }
}

/// The name of a class member, `None` for a computed or private (`#x`) key.
pub(super) fn prop_name_key(key: &swc_ecma_ast::PropName) -> Option<String> {
    match key {
        swc_ecma_ast::PropName::Ident(i) => Some(i.sym.to_string()),
        swc_ecma_ast::PropName::Str(s) => Some(s.value.to_string_lossy().into_owned()),
        swc_ecma_ast::PropName::Num(n) => Some(js_number_key(n.value)),
        _ => None,
    }
}

pub(super) fn enum_value_type(v: &EnumValue) -> &'static str {
    match v {
        EnumValue::Str(_) => "string",
        EnumValue::Num(_) => "number",
    }
}

/// An enum value as JSON, a whole number written as an integer (`1`, not `1.0`).
pub(super) fn enum_value_json(v: &EnumValue) -> Value {
    match v {
        EnumValue::Str(s) => Value::String(s.clone()),
        EnumValue::Num(n) => number_json(*n),
    }
}

/// A number as JSON, written as an integer when it is a whole one.
pub(crate) fn number_json(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

pub(super) fn entity_name(e: &TsEntityName) -> String {
    match e {
        TsEntityName::Ident(i) => i.sym.to_string(),
        TsEntityName::TsQualifiedName(q) => {
            format!("{}.{}", entity_name(&q.left), q.right.sym)
        }
    }
}

/// The keys a lowered string-literal union admits: `enum` values of a
/// `string` schema, or of every `anyOf` branch, through component `$ref`s.
pub(super) fn string_enum_keys(
    schemas: &IndexMap<String, Value>,
    schema: &Value,
    depth: usize,
) -> Option<Vec<String>> {
    const MAX_REF_DEPTH: usize = 8;
    if depth >= MAX_REF_DEPTH {
        return None;
    }
    if let Some(name) = schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
    {
        return string_enum_keys(schemas, schemas.get(name)?, depth + 1);
    }
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array) {
        let mut keys: Vec<String> = Vec::new();
        for branch in branches {
            for key in string_enum_keys(schemas, branch, depth + 1)? {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        return Some(keys);
    }
    if schema.get("type").and_then(Value::as_str) != Some("string") {
        return None;
    }
    schema
        .get("enum")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_string))
        .collect()
}

/// A class reference (`Dto`, `Models.Dto`) as a type-entity name.
pub(super) fn entity_name_of(expr: &Expr) -> Option<TsEntityName> {
    match expr {
        Expr::Ident(id) => Some(TsEntityName::Ident(id.clone())),
        Expr::Member(m) => {
            let swc_ecma_ast::MemberProp::Ident(prop) = &m.prop else {
                return None;
            };
            Some(TsEntityName::TsQualifiedName(Box::new(
                swc_ecma_ast::TsQualifiedName {
                    span: m.span,
                    left: entity_name_of(&m.obj)?,
                    right: prop.clone(),
                },
            )))
        }
        _ => None,
    }
}

/// How an `extends` clause nestoa cannot lower is named in `x-unresolved`.
pub(super) fn heritage_label(expr: &Expr) -> String {
    match expr {
        Expr::Call(call) => match &call.callee {
            swc_ecma_ast::Callee::Expr(callee) => match entity_name_of(callee) {
                Some(name) => format!("{}(…)", entity_name(&name)),
                None => "extends".to_string(),
            },
            _ => "extends".to_string(),
        },
        Expr::Paren(p) => heritage_label(&p.expr),
        _ => entity_name_of(expr)
            .map(|n| entity_name(&n))
            .unwrap_or_else(|| "extends".to_string()),
    }
}

/// Build a `$ref` JSON value pointing at a named component schema.
pub(super) fn ref_value(name: &str) -> Value {
    json!({ "$ref": format!("#/components/schemas/{name}") })
}

pub fn sanitize_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn decorator_name(d: &swc_ecma_ast::Decorator) -> String {
    match &*d.expr {
        Expr::Call(c) => {
            if let swc_ecma_ast::Callee::Expr(e) = &c.callee {
                callee_name(e)
            } else {
                String::new()
            }
        }
        e => callee_name(e),
    }
}

fn callee_name(e: &Expr) -> String {
    match e {
        Expr::Ident(i) => i.sym.to_string(),
        Expr::Member(m) => {
            let prop = match &m.prop {
                swc_ecma_ast::MemberProp::Ident(i) => i.sym.to_string(),
                _ => String::new(),
            };
            format!("{}.{}", callee_name(&m.obj), prop)
        }
        _ => String::new(),
    }
}

/// Make a schema map a legal place to hang annotation keywords.
///
/// A `$ref` with siblings is valid 3.1, but the JSON Reference semantics of
/// 3.0.x (and a lot of tooling that still follows them, Swagger Editor
/// included: "All other properties in a $ref object are ignored") discard
/// everything beside the `$ref`. Moving the reference into
/// `allOf: [{ $ref }]` keeps the same meaning in 3.1 while giving the
/// siblings a real schema object to apply to in 3.0 consumers too.
fn ref_to_allof(m: &mut Map<String, Value>) {
    let Some(r) = m.remove("$ref") else {
        return;
    };
    let mut branches = vec![json!({ "$ref": r })];
    if let Some(Value::Array(existing)) = m.remove("allOf") {
        branches.extend(existing);
    }
    m.insert("allOf".into(), Value::Array(branches));
}

/// Give `schema` a `description`, unless it already has one.
pub fn describe(schema: &mut Value, description: &str) {
    if let Value::Object(m) = schema
        && !m.contains_key("description")
    {
        ref_to_allof(m);
        m.insert("description".into(), Value::String(description.to_string()));
    }
}

pub(super) fn attach_doc(schema: &mut Value, doc: &JsDoc) {
    if let Value::Object(m) = schema {
        attach_doc_to_map(m, doc);
    }
}

pub(super) fn attach_doc_to_map(m: &mut Map<String, Value>, doc: &JsDoc) {
    let combined = match (&doc.summary, &doc.description) {
        (Some(s), Some(d)) => Some(format!("{s}\n\n{d}")),
        (Some(s), None) => Some(s.clone()),
        (None, Some(d)) => Some(d.clone()),
        (None, None) => None,
    };
    let description = combined.filter(|_| !m.contains_key("description"));
    if description.is_none() && !doc.deprecated && doc.example.is_none() {
        return;
    }
    let example = doc.example.as_deref().map(|raw| {
        let types: Vec<&str> = match m.get("type") {
            Some(Value::String(t)) => vec![t.as_str()],
            Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        crate::jsdoc::example_value(raw, &types)
    });
    // Only worth restructuring once there is actually a sibling to carry.
    ref_to_allof(m);
    match description {
        Some(c) => {
            m.insert("description".into(), Value::String(c));
        }
        // An inherited description (`id: Book['id']`) still gets the reason.
        None => {
            if let Some(reason) = &doc.deprecated_reason
                && let Some(Value::String(d)) = m.get_mut("description")
            {
                d.push_str(&format!("\n\nDeprecated: {reason}"));
            }
        }
    }
    if doc.deprecated {
        m.insert("deprecated".into(), Value::Bool(true));
    }
    if let Some(ex) = example {
        m.insert("example".into(), ex);
    }
}
