//! The `@EventPattern`/`@MessagePattern` handlers of controllers, which receive.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Map, Value, json};
use swc_ecma_ast::{Class, ClassMember, Expr, Function, Pat, Prop, PropOrSpread, TsType};

use super::infer::entity_last;
use super::object::key_text;
use super::{Action, EventExtractor, EventOperation, project_class};
use crate::routes::{first_arg, prop_name_text, strip_suffix_ci};
use crate::schema::{decorator_name, wire_schema};
use crate::symbols::Project;

impl<'a> EventExtractor<'a> {
    /// The handlers of a controller, its inherited ones included.
    pub(super) fn consumers(
        &mut self,
        file: &Path,
        class_name: &str,
        class: &Class,
        out: &mut Vec<EventOperation>,
    ) {
        let tag = strip_suffix_ci(class_name, "Controller").to_string();
        let mut seen = std::collections::HashSet::new();
        let mut owner = (file.to_path_buf(), None::<crate::symbols::Shared<Class>>);
        let mut walked = std::collections::HashSet::new();
        loop {
            let current: &Class = owner.1.as_deref().unwrap_or(class);
            if !walked.insert((owner.0.clone(), current.span.lo)) {
                break;
            }
            let mut declared = Vec::new();
            for member in &current.body {
                let ClassMember::Method(m) = member else {
                    continue;
                };
                let name = prop_name_text(&m.key);
                if m.is_static || m.function.body.is_none() {
                    continue;
                }
                if name.is_empty() || !seen.contains(&name) {
                    let handler = format!("{class_name}.{name}");
                    self.consumer(&owner.0, file, &handler, &tag, m, out);
                }
                if !name.is_empty() {
                    declared.push(name);
                }
            }
            seen.extend(declared);
            let Some(base) = current
                .super_class
                .as_deref()
                .and_then(crate::constval::dotted_name)
                .and_then(|n| project_class(self.project, &owner.0, &n))
            else {
                break;
            };
            owner = (base.0, Some(base.1));
        }
    }

    /// The operation of a handler declared in `file`, of a class in
    /// `class_file`.
    fn consumer(
        &mut self,
        file: &Path,
        class_file: &Path,
        handler: &str,
        tag: &str,
        m: &swc_ecma_ast::ClassMethod,
        out: &mut Vec<EventOperation>,
    ) {
        let Some(pattern) = m.function.decorators.iter().find(|d| {
            matches!(
                decorator_name(d).as_str(),
                "EventPattern" | "MessagePattern"
            )
        }) else {
            return;
        };
        let Some(channels) = first_arg(pattern).and_then(|e| {
            object_pattern(self.project, file, e, 0)
                .map(|p| vec![p])
                .or_else(|| crate::constval::strings(self.project, file, e))
        }) else {
            crate::diag::warn(format!(
                "{handler}: cannot evaluate its {} pattern; it is left out",
                decorator_name(pattern)
            ));
            return;
        };
        let payload = self.consumer_payload(file, &m.function);
        let doc = self
            .project
            .files
            .get(file)
            .and_then(|f| f.docs.jsdoc(m.span.lo))
            .unwrap_or_default();
        for channel in channels {
            out.push(EventOperation {
                action: Action::Receive,
                channel,
                payload: payload.clone(),
                handler: handler.to_string(),
                file: class_file.to_path_buf(),
                tag: tag.to_string(),
                summary: doc.summary.clone(),
                description: doc.description.clone(),
            });
        }
    }

    /// The type of the `@Payload()` parameter, or the object of the
    /// properties `@Payload('key')` parameters read. Without either, NestJS
    /// passes the payload as the first undecorated parameter.
    fn consumer_payload(&mut self, file: &Path, function: &Function) -> Value {
        let mut whole: Option<Value> = None;
        let mut properties = Map::new();
        let mut required = Vec::new();
        for p in &function.params {
            let Some(d) = p.decorators.iter().find(|d| decorator_name(d) == "Payload") else {
                continue;
            };
            let key = first_arg(d).and_then(|e| crate::constval::string(self.project, file, e));
            match key {
                Some(key) => {
                    let required_key = Value::String(key.clone());
                    if !matches!(&p.pat, Pat::Ident(i) if i.optional)
                        && !matches!(&p.pat, Pat::Assign(_))
                        && !self.pat_admits_undefined(file, &p.pat)
                        && !required.contains(&required_key)
                    {
                        required.push(required_key);
                    }
                    let schema = wire_schema(self.param_schema(file, &p.pat, false));
                    properties.insert(key, schema);
                }
                None => whole = Some(self.param_schema(file, &p.pat, true)),
            }
        }
        if let Some(schema) = whole {
            return schema;
        }
        if !properties.is_empty() {
            let mut object = Map::new();
            object.insert("type".into(), json!("object"));
            object.insert("properties".into(), Value::Object(properties));
            if !required.is_empty() {
                object.insert("required".into(), Value::Array(required));
            }
            return Value::Object(object);
        }
        match function.params.first() {
            Some(p) if p.decorators.is_empty() => self.param_schema(file, &p.pat, true),
            _ => Value::Null,
        }
    }

    /// Whether a parameter's declared type admits `undefined`.
    fn pat_admits_undefined(&mut self, file: &Path, pat: &Pat) -> bool {
        let Pat::Ident(i) = pat else {
            return false;
        };
        i.type_ann
            .as_ref()
            .is_some_and(|t| self.schema_ctx().admits_undefined(file, &t.type_ann, 0))
    }

    fn param_schema(&mut self, file: &Path, pat: &Pat, root: bool) -> Value {
        let ty = match pat {
            Pat::Ident(i) => i.type_ann.as_deref(),
            Pat::Object(o) => o.type_ann.as_deref(),
            Pat::Assign(a) => match &*a.left {
                Pat::Ident(i) => i.type_ann.as_deref(),
                _ => None,
            },
            _ => None,
        };
        match ty {
            Some(t) => self.type_schema(file, &t.type_ann, root),
            None => json!({ "x-unresolved": "payload" }),
        }
    }

    /// `ty` lowered; at the `root` of a message payload, unwrapped from the
    /// `payloadWrappers` around it.
    pub(super) fn type_schema(&mut self, file: &Path, ty: &TsType, root: bool) -> Value {
        let ty = if root {
            unwrap_wrappers(ty, &self.asyncapi.payload_wrappers)
        } else {
            ty
        };
        self.schema_ctx().ts_type_to_schema(file, ty)
    }
}

/// The route NestJS matches an object pattern by: its keys sorted, values
/// written as JSON (`{ cmd: 'sum' }` is `{"cmd":"sum"}`).
pub(super) fn object_pattern(
    project: &Project,
    file: &Path,
    expr: &Expr,
    depth: usize,
) -> Option<String> {
    const MAX_DEPTH: usize = 16;
    if depth > MAX_DEPTH {
        return None;
    }
    let o = match crate::constval::unwrap(expr) {
        Expr::Object(o) => o,
        Expr::Ident(i) => {
            let (decl_file, c) = project.resolve_const(file, &i.sym)?;
            return object_pattern(project, &decl_file, c.init(), depth + 1);
        }
        _ => return None,
    };
    let mut entries = Vec::new();
    for prop in &o.props {
        let PropOrSpread::Prop(p) = prop else {
            return None;
        };
        let Prop::KeyValue(kv) = &**p else {
            return None;
        };
        let key = key_text(project, file, &kv.key, &HashMap::new())?;
        let value = match object_pattern(project, file, &kv.value, depth + 1) {
            Some(nested) => nested,
            None => match crate::constval::value(project, file, &kv.value)? {
                crate::symbols::EnumValue::Str(s) => format!("\"{s}\""),
                crate::symbols::EnumValue::Num(_) => {
                    crate::constval::string(project, file, &kv.value)?
                }
            },
        };
        entries.push((key, value));
    }
    entries.sort();
    let fields: Vec<String> = entries
        .into_iter()
        .map(|(k, v)| format!("\"{k}\":{v}"))
        .collect();
    Some(format!("{{{}}}", fields.join(",")))
}

/// `ty` with every `wrappers` envelope around it replaced by its first type
/// argument.
fn unwrap_wrappers<'t>(mut ty: &'t TsType, wrappers: &[String]) -> &'t TsType {
    loop {
        match ty {
            TsType::TsParenthesizedType(p) => ty = &p.type_ann,
            // What an awaited call returns, lowering unwraps it anyway.
            TsType::TsTypeRef(r)
                if wrappers.contains(&entity_last(&r.type_name))
                    || entity_last(&r.type_name) == "Promise" =>
            {
                match r.type_params.as_ref().and_then(|a| a.params.first()) {
                    Some(arg) => ty = arg,
                    None => return ty,
                }
            }
            _ => return ty,
        }
    }
}
