//! The schema of an object literal a publish call sends, and its keys.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Map, Value, json};
use swc_ecma_ast::{Expr, Prop, PropOrSpread};

use super::EventExtractor;
use super::infer::reads_any;
use super::scope::{Binding, Scope};
use crate::routes::prop_name_text;
use crate::symbols::Project;

impl<'a> EventExtractor<'a> {
    /// An object literal, its properties in source order: a later property
    /// or spread replaces an earlier one of the same name.
    pub(super) fn object_schema(
        &mut self,
        file: &Path,
        o: &swc_ecma_ast::ObjectLit,
        scope: &Scope,
        depth: usize,
    ) -> Value {
        // `{ ...x }` copies an object `x`, whatever its shape, and an
        // `undefined` one gives `{}`.
        if let [PropOrSpread::Spread(s)] = o.props.as_slice() {
            let empty = json!({ "type": "object", "maxProperties": 0 });
            let spread = self.expr_schema(file, &s.expr, scope, depth + 1, false);
            if spread.is_null() {
                return empty;
            }
            let mut branches = match spread.get("anyOf").and_then(Value::as_array) {
                Some(branches) => branches.clone(),
                None => vec![spread.clone()],
            };
            if !branches
                .iter()
                .all(|b| self.components.flatten(b).is_some())
            {
                return self.unresolved_expr(file, &Expr::Object(o.clone()));
            }
            if !self.may_be_undefined(file, &s.expr, scope, depth + 1) {
                return spread;
            }
            branches.push(empty);
            return json!({ "anyOf": branches });
        }
        if !keys_known(self.project, file, o, scope.locals) {
            return self.unresolved_expr(file, &Expr::Object(o.clone()));
        }
        let mut properties = Map::new();
        let mut required: Vec<String> = Vec::new();
        for prop in &o.props {
            let (key, schema, absent) = match prop {
                PropOrSpread::Spread(s) => {
                    let spread = self.expr_schema(file, &s.expr, scope, depth + 1, false);
                    if spread.is_null() {
                        continue;
                    }
                    // An `undefined` operand spreads nothing: none of its properties is sure.
                    let sure = !self.may_be_undefined(file, &s.expr, scope, depth + 1);
                    // A dictionary may override any property, which one is unknown.
                    let Some(spread) = self
                        .components
                        .flatten(&spread)
                        .filter(|s| !is_dictionary(s))
                    else {
                        return self.unresolved_expr(file, &Expr::Object(o.clone()));
                    };
                    let spread_required: Vec<&str> = spread
                        .get("required")
                        .and_then(Value::as_array)
                        .filter(|_| sure)
                        .map(|r| r.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    if let Some(Value::Object(props)) = spread.get("properties") {
                        for (key, schema) in props {
                            if spread_required.contains(&key.as_str()) {
                                properties.insert(key.clone(), schema.clone());
                                if !required.contains(key) {
                                    required.push(key.clone());
                                }
                                continue;
                            }
                            // An optional property may leave the earlier one.
                            let merged = match properties.get(key) {
                                Some(earlier) if earlier != schema => {
                                    json!({ "anyOf": [earlier, schema] })
                                }
                                _ => schema.clone(),
                            };
                            properties.insert(key.clone(), merged);
                        }
                    }
                    continue;
                }
                PropOrSpread::Prop(p) => match &**p {
                    Prop::KeyValue(kv) => (
                        key_text(self.project, file, &kv.key, scope.locals).unwrap_or_default(),
                        self.expr_schema(file, &kv.value, scope, depth + 1, false),
                        self.may_be_undefined(file, &kv.value, scope, depth + 1),
                    ),
                    Prop::Shorthand(id) => {
                        let value = Expr::Ident(id.clone());
                        (
                            id.sym.to_string(),
                            self.expr_schema(file, &value, scope, depth + 1, false),
                            self.may_be_undefined(file, &value, scope, depth + 1),
                        )
                    }
                    _ => continue,
                },
            };
            if key.is_empty() {
                continue;
            }
            required.retain(|k| *k != key);
            if schema.is_null() {
                properties.shift_remove(&key);
                continue;
            }
            if !absent {
                required.push(key.clone());
            }
            properties.insert(key, schema);
        }
        // Required in the order the properties come.
        required.sort_by_key(|k| properties.keys().position(|p| p == k));
        let mut object = Map::new();
        object.insert("type".into(), json!("object"));
        if !properties.is_empty() {
            object.insert("properties".into(), Value::Object(properties));
        }
        if !required.is_empty() {
            object.insert("required".into(), json!(required));
        }
        Value::Object(object)
    }
}

/// Whether an object schema admits properties it does not name.
fn is_dictionary(object: &Map<String, Value>) -> bool {
    ["additionalProperties", "patternProperties"]
        .iter()
        .any(|k| object.get(*k).is_some_and(|v| v != &Value::Bool(false)))
}

/// The name a property key gives, a computed one evaluated; `None` when it
/// cannot be.
pub(super) fn key_text(
    project: &Project,
    file: &Path,
    key: &swc_ecma_ast::PropName,
    locals: &HashMap<String, Option<Binding>>,
) -> Option<String> {
    match key {
        swc_ecma_ast::PropName::Computed(c) if reads_any(&c.expr, locals) => None,
        swc_ecma_ast::PropName::Computed(c) => crate::constval::string(project, file, &c.expr),
        key => Some(prop_name_text(key)).filter(|k| !k.is_empty()),
    }
}

/// Whether every entry of an object literal is a property whose key can be
/// named, or a spread.
pub(super) fn keys_known(
    project: &Project,
    file: &Path,
    o: &swc_ecma_ast::ObjectLit,
    locals: &HashMap<String, Option<Binding>>,
) -> bool {
    o.props.iter().all(|p| match p {
        PropOrSpread::Prop(p) => match &**p {
            Prop::KeyValue(kv) => key_text(project, file, &kv.key, locals).is_some(),
            Prop::Shorthand(_) => true,
            // Their values, and what they overwrite, are not inferred.
            _ => false,
        },
        PropOrSpread::Spread(_) => true,
    })
}

/// The value of `key` in an object literal, a shorthand property included.
pub(super) fn object_member(
    project: &Project,
    file: &Path,
    o: &swc_ecma_ast::ObjectLit,
    key: &str,
    locals: &HashMap<String, Option<Binding>>,
) -> Option<Expr> {
    o.props.iter().rev().find_map(|p| match p {
        PropOrSpread::Prop(p) => match &**p {
            Prop::KeyValue(kv)
                if key_text(project, file, &kv.key, locals).as_deref() == Some(key) =>
            {
                Some((*kv.value).clone())
            }
            Prop::Shorthand(id) if id.sym == key => Some(Expr::Ident(id.clone())),
            _ => None,
        },
        PropOrSpread::Spread(_) => None,
    })
}
