//! Message events of a NestJS service: the `@EventPattern`/`@MessagePattern`
//! handlers of its controllers, which receive, and the configured publish
//! calls of any class, which send. `asyncapi.rs` assembles them into a
//! document.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use swc_ecma_ast::{
    Class, ClassMember, Expr, Function, ParamOrTsParamProp, Prop, PropOrSpread, TsParamPropParam,
    TsType,
};

use crate::config::{AsyncApi, Config};
use crate::routes::{module_classes, prop_name_text};
use crate::schema::{ComponentSchemas, SchemaCtx, decorator_name};
use crate::symbols::{Project, Symbol};

mod consumers;
mod infer;
mod publishers;
mod scope;

use infer::reads_any;
use scope::{Binding, Scope, declared_type};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    Send,
    Receive,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Receive => "receive",
        }
    }
}

/// One message a handler receives or a method sends on a channel.
#[derive(Clone, Debug)]
pub struct EventOperation {
    pub action: Action,
    /// The pattern, which is the channel's address.
    pub channel: String,
    /// The payload schema; `null` when the message carries none.
    pub payload: Value,
    /// `Class.method`.
    pub handler: String,
    /// The file of the handler's class.
    pub file: PathBuf,
    pub tag: String,
    pub summary: Option<String>,
    pub description: Option<String>,
}

/// How deep an expression's type is followed through the locals it reads.
const MAX_INFERENCE_DEPTH: usize = 8;

pub struct EventExtractor<'a> {
    pub config: &'a Config,
    pub asyncapi: &'a AsyncApi,
    pub project: &'a Project,
    pub entry_files: &'a [PathBuf],
    pub components: &'a mut ComponentSchemas,
}

impl<'a> EventExtractor<'a> {
    pub fn extract_all(&mut self) -> Vec<EventOperation> {
        let mut out = Vec::new();
        let project = self.project;
        for file in self.entry_files {
            let Some(parsed) = project.files.get(file) else {
                continue;
            };
            for (name, class) in module_classes(file, &parsed.module) {
                if class
                    .decorators
                    .iter()
                    .any(|d| decorator_name(d) == "Controller")
                {
                    self.consumers(file, &name, class, &mut out);
                }
                self.publishers(file, &name, class, &mut out);
            }
        }
        out
    }

    fn schema_ctx(&mut self) -> SchemaCtx<'_> {
        SchemaCtx {
            project: self.project,
            components: self.components,
            type_env: None,
            inline_generics: false,
            current_owner: None,
            instantiating: Vec::new(),
            passthrough_types: &self.config.passthrough_types,
        }
    }

    /// An object literal, its properties in source order: a later property
    /// or spread replaces an earlier one of the same name.
    fn object_schema(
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

fn project_class(
    project: &Project,
    file: &Path,
    name: &str,
) -> Option<(PathBuf, crate::symbols::Shared<Class>)> {
    match project.resolve(file, name)? {
        (base_file, Symbol::Class(c)) => Some((base_file, c)),
        _ => None,
    }
}

/// The name a property key gives, a computed one evaluated; `None` when it
/// cannot be.
fn key_text(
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
fn keys_known(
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
fn object_member(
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

/// A declared type, with the file it is written in.
type Declared = Option<(PathBuf, TsType)>;

/// The class and the classes it extends, the class first, with their files.
fn class_chain(project: &Project, file: &Path, class: &Class) -> Vec<(PathBuf, Class)> {
    let mut chain = vec![(file.to_path_buf(), class.clone())];
    let mut walked = std::collections::HashSet::new();
    walked.insert((file.to_path_buf(), class.span.lo));
    while let Some((file, class)) = chain.last() {
        let Some((base_file, base)) = class
            .super_class
            .as_deref()
            .and_then(crate::constval::dotted_name)
            .and_then(|n| project_class(project, file, &n))
        else {
            break;
        };
        if !walked.insert((base_file.clone(), base.span.lo)) {
            break;
        }
        chain.push((base_file, (*base).clone()));
    }
    chain
}

/// The declared return type of each method of a class, inherited ones
/// included. A method whose callable signatures return different types has
/// none: which one a call picks is not known.
fn class_methods(chain: &[(PathBuf, Class)]) -> HashMap<String, Declared> {
    let mut methods: HashMap<String, Declared> = HashMap::new();
    for (file, class) in chain {
        let mut own: HashMap<String, Vec<&Function>> = HashMap::new();
        for member in &class.body {
            // `this` in an instance member: statics live on the class.
            if let ClassMember::Method(m) = member
                && !m.is_static
            {
                own.entry(prop_name_text(&m.key))
                    .or_default()
                    .push(&m.function);
            }
        }
        for (name, signatures) in own {
            methods.entry(name).or_insert_with(|| {
                let signatures = signatures
                    .iter()
                    .map(|f| (f.body.is_some(), f.return_type.as_deref()));
                callable_return(signatures).map(|t| (file.clone(), t.clone()))
            });
        }
    }
    methods
}

/// The return type every callable signature of an overloaded function
/// declares, given each signature's (has a body, return type). With
/// overloads, the implementation is not callable.
pub(crate) fn callable_return<'t>(
    signatures: impl Iterator<Item = (bool, Option<&'t swc_ecma_ast::TsTypeAnn>)>,
) -> Option<&'t TsType> {
    use swc_common::EqIgnoreSpan;
    let signatures: Vec<_> = signatures.collect();
    let overloaded = signatures.iter().any(|(body, _)| !body);
    let mut callable = signatures
        .iter()
        .filter(|(body, _)| !overloaded || !body)
        .map(|(_, ty)| ty.map(|t| &*t.type_ann));
    let first = callable.next()??;
    callable
        .all(|t| t.is_some_and(|t| t.eq_ignore_span(first)))
        .then_some(first)
}

/// The declared type of each field of a class, inherited ones and
/// constructor parameter properties included; `None` for a field declared
/// without one.
fn class_fields(chain: &[(PathBuf, Class)]) -> HashMap<String, Declared> {
    let mut fields = HashMap::new();
    for (file, class) in chain {
        let declared = |t: Option<&swc_ecma_ast::TsTypeAnn>, optional: bool| {
            t.map(|t| (file.clone(), declared_type(&t.type_ann, optional)))
        };
        for member in &class.body {
            match member {
                ClassMember::ClassProp(p) if !p.is_static => {
                    fields
                        .entry(prop_name_text(&p.key))
                        .or_insert_with(|| declared(p.type_ann.as_deref(), p.is_optional));
                }
                ClassMember::Constructor(c) => {
                    for p in &c.params {
                        let ident = match p {
                            ParamOrTsParamProp::TsParamProp(p) => match &p.param {
                                TsParamPropParam::Ident(i) => Some(i),
                                TsParamPropParam::Assign(a) => a.left.as_ident(),
                            },
                            ParamOrTsParamProp::Param(_) => None,
                        };
                        if let Some(i) = ident {
                            fields
                                .entry(i.id.sym.to_string())
                                .or_insert_with(|| declared(i.type_ann.as_deref(), i.id.optional));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    fields
}

#[cfg(test)]
mod tests;
