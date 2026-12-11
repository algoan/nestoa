//! Lowering of declarations: classes, their heritage, members and initialisers.

use std::path::Path;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use swc_common::{Span, Spanned};
use swc_ecma_ast::{Expr, Lit, TsTypeElement, TsTypeParamInstantiation, TsTypeRef};

use crate::symbols::{EnumValue, Symbol, enum_member_values};

use super::SchemaCtx;
use super::edit::{ObjectEdit, inherited_object, string_array_keys};
use super::names::{
    attach_doc, attach_doc_to_map, decorator_name, entity_name_of, enum_value_json,
    enum_value_type, heritage_label, prop_name_key, property_key,
};
use super::union::wire_schema;
use super::validators::constrain;

/// What `SchemaCtx::class_member` reads off a class field or a constructor
/// parameter property.
struct ClassMember<'a> {
    span: Span,
    decorators: &'a [swc_ecma_ast::Decorator],
    type_ann: Option<&'a swc_ecma_ast::TsTypeAnn>,
    init: Option<&'a Expr>,
    /// Declared with `?`.
    optional: bool,
}

impl<'a> SchemaCtx<'a> {
    /// The schema a class inherits from its `extends` clause: a plain or
    /// namespace-qualified class, or a `@nestjs/mapped-types` /
    /// `@nestjs/swagger` helper call, which may nest
    /// (`PartialType(OmitType(CreateDto, ['id']))`). `None` when any part of it
    /// cannot be lowered, rather than a partial result.
    fn heritage_schema(
        &mut self,
        file: &Path,
        expr: &Expr,
        type_args: Option<&TsTypeParamInstantiation>,
    ) -> Option<Value> {
        match expr {
            Expr::Ident(_) | Expr::Member(_) => {
                let reference = TsTypeRef {
                    span: expr.span(),
                    type_name: entity_name_of(expr)?,
                    type_params: type_args.map(|a| Box::new(a.clone())),
                };
                Some(self.type_ref_schema(file, &reference))
            }
            Expr::Paren(p) => self.heritage_schema(file, &p.expr, type_args),
            Expr::Call(call) => {
                let swc_ecma_ast::Callee::Expr(callee) = &call.callee else {
                    return None;
                };
                let helper = self.mapped_type_helper(file, callee)?;
                let mut args = call.args.iter().map(|a| a.expr.as_ref());
                if helper == "IntersectionType" {
                    let parts = args
                        .map(|a| self.heritage_schema(file, a, None))
                        .collect::<Option<Vec<Value>>>()?;
                    return Some(json!({ "allOf": parts }));
                }
                let base = self.heritage_schema(file, args.next()?, None)?;
                let edit = match helper.as_str() {
                    "PartialType" => ObjectEdit::AllOptional,
                    "OmitType" => ObjectEdit::Omit(string_array_keys(args.next()?)?),
                    _ => ObjectEdit::Pick(string_array_keys(args.next()?)?),
                };
                Some(self.reshape_object(base, &edit))
            }
            _ => None,
        }
    }

    /// A class field as `(name, schema, optional)`, or nothing when it never
    /// reaches the wire. A `static` member lives on the constructor, never on
    /// an instance, and routinely holds internals (a logger, a cache).
    /// Accessibility is deliberately *not* considered: TypeScript erases
    /// `private`, so such a field is still serialized.
    fn class_prop(
        &mut self,
        file: &Path,
        p: &swc_ecma_ast::ClassProp,
        hidden: &mut Vec<String>,
    ) -> Vec<(String, Value, bool)> {
        if p.is_static {
            return Vec::new();
        }
        let Some(name) = prop_name_key(&p.key) else {
            return Vec::new();
        };
        let member = ClassMember {
            span: p.span,
            decorators: &p.decorators,
            type_ann: p.type_ann.as_deref(),
            init: p.value.as_deref(),
            optional: p.is_optional,
        };
        self.class_member(file, name, member, hidden)
            .into_iter()
            .collect()
    }

    /// A constructor parameter property (`constructor(public name: string)`),
    /// which declares a field like a class property does.
    fn param_prop(
        &mut self,
        file: &Path,
        pp: &swc_ecma_ast::TsParamProp,
        hidden: &mut Vec<String>,
    ) -> Option<(String, Value, bool)> {
        let (binding, init) = match &pp.param {
            swc_ecma_ast::TsParamPropParam::Ident(b) => (b, None),
            swc_ecma_ast::TsParamPropParam::Assign(a) => match &*a.left {
                swc_ecma_ast::Pat::Ident(b) => (b, Some(&*a.right)),
                _ => return None,
            },
        };
        let member = ClassMember {
            span: pp.span,
            decorators: &pp.decorators,
            type_ann: binding.type_ann.as_deref(),
            init,
            optional: binding.id.optional,
        };
        self.class_member(file, binding.id.sym.to_string(), member, hidden)
    }

    /// Lower a class member as `(name, schema, optional)`, or nothing when
    /// its JSDoc or decorators keep it off the wire. That is decided before
    /// its type is lowered, so a hidden member's types never become components.
    /// A hidden member's name is pushed to `hidden`.
    fn class_member(
        &mut self,
        file: &Path,
        name: String,
        member: ClassMember,
        hidden: &mut Vec<String>,
    ) -> Option<(String, Value, bool)> {
        let doc = self.jsdoc(file, member.span);
        // `@internal`/`@private` members never reach the wire.
        if doc.as_ref().is_some_and(|d| d.internal) || member.decorators.iter().any(hides_property)
        {
            hidden.push(name);
            return None;
        }
        let mut schema = wire_schema(match (member.type_ann, member.init) {
            (Some(t), _) => self.ts_type_to_schema(file, &t.type_ann),
            (None, Some(init)) => self.initializer_schema(file, init),
            (None, None) => json!({}),
        });
        for d in member.decorators {
            if let Some((constraints, each)) = self.class_validator_constraints(file, d) {
                for c in &constraints {
                    constrain(&mut schema, c, each);
                }
            }
        }
        if let Some(doc) = &doc {
            attach_doc(&mut schema, doc);
        }
        let optional = member.optional
            || match (member.type_ann, member.init) {
                (Some(t), _) => self.admits_undefined(file, &t.type_ann, 0),
                (None, Some(init)) => self.asserted_undefined(file, init),
                (None, None) => false,
            }
            || member.decorators.iter().any(marks_optional);
        Some((name, schema, optional))
    }

    /// The type TypeScript infers for an unannotated field from its
    /// initialiser, widened as for a mutable field (`a = 1` is a `number`).
    pub(crate) fn initializer_schema(&mut self, file: &Path, init: &Expr) -> Value {
        match init {
            Expr::Lit(Lit::Str(_)) | Expr::Tpl(_) => json!({ "type": "string" }),
            Expr::Lit(Lit::Num(_)) => json!({ "type": "number" }),
            Expr::Lit(Lit::Bool(_)) => json!({ "type": "boolean" }),
            Expr::Unary(u)
                if matches!(
                    u.op,
                    swc_ecma_ast::UnaryOp::Minus | swc_ecma_ast::UnaryOp::Plus
                ) && matches!(*u.arg, Expr::Lit(Lit::Num(_))) =>
            {
                json!({ "type": "number" })
            }
            Expr::New(n) if matches!(&*n.callee, Expr::Ident(id) if id.sym == "Date") => {
                json!({ "type": "string", "format": "date-time" })
            }
            Expr::TsAs(a) => self.ts_type_to_schema(file, &a.type_ann),
            Expr::Paren(p) => self.initializer_schema(file, &p.expr),
            _ => {
                let text = self
                    .project
                    .files
                    .get(file)
                    .and_then(|f| f.text(init.span()));
                json!({ "x-unresolved": text.unwrap_or_else(|| "initializer".to_string()) })
            }
        }
    }

    pub fn symbol_to_schema(&mut self, file: &Path, sym: &Symbol) -> Value {
        match sym {
            Symbol::Interface(i) => {
                let mut props: IndexMap<String, Value> = IndexMap::new();
                let mut required: Vec<String> = Vec::new();
                let mut all_of: Vec<Value> = Vec::new();
                for parent in i.decls().flat_map(|d| &d.extends) {
                    all_of.push(
                        self.heritage_schema(file, &parent.expr, parent.type_args.as_deref())
                            .unwrap_or_else(
                                || json!({ "x-unresolved": heritage_label(&parent.expr) }),
                            ),
                    );
                }
                for el in i.decls().flat_map(|d| &d.body.body) {
                    if let TsTypeElement::TsPropertySignature(p) = el {
                        let Some(name) = property_key(&p.key) else {
                            continue;
                        };
                        let doc = self.jsdoc(file, p.span);
                        // `@internal`/`@private` members never reach the wire.
                        if doc.as_ref().is_some_and(|d| d.internal) {
                            continue;
                        }
                        let mut schema = p
                            .type_ann
                            .as_ref()
                            .map(|t| self.nested_schema(file, &t.type_ann))
                            .unwrap_or_else(|| json!({}));
                        if let Some(doc) = &doc {
                            attach_doc(&mut schema, doc);
                        }
                        let optional = p.optional
                            || p.type_ann
                                .as_ref()
                                .is_some_and(|t| self.admits_undefined(file, &t.type_ann, 0));
                        props.insert(name.clone(), schema);
                        if !optional && !required.contains(&name) {
                            required.push(name);
                        }
                    }
                }
                let mut object = Map::new();
                object.insert("type".into(), Value::String("object".into()));
                object.insert(
                    "properties".into(),
                    Value::Object(props.into_iter().collect()),
                );
                if !required.is_empty() {
                    object.insert(
                        "required".into(),
                        Value::Array(required.into_iter().map(Value::String).collect()),
                    );
                }
                let object_schema = Value::Object(object);
                let mut schema = if all_of.is_empty() {
                    object_schema
                } else {
                    all_of.push(object_schema);
                    json!({ "allOf": all_of })
                };
                if let Some(doc) = self.jsdoc(file, i.span) {
                    attach_doc(&mut schema, &doc);
                }
                schema
            }
            Symbol::TypeAlias(t) => self.ts_type_to_schema(file, &t.type_ann),
            Symbol::Enum(e) => {
                let values: Option<Vec<EnumValue>> =
                    enum_member_values(e).into_iter().map(|(_, v)| v).collect();
                let mut obj = Map::new();
                match values {
                    Some(values) => {
                        let mut types: Vec<&str> = Vec::new();
                        for v in &values {
                            let t = enum_value_type(v);
                            if !types.contains(&t) {
                                types.push(t);
                            }
                        }
                        match types.as_slice() {
                            // `enum Empty {}` admits no value; `type`/`enum`
                            // arrays must be non-empty, so say it with `not`.
                            [] => {
                                obj.insert("not".into(), json!({}));
                            }
                            [one] => {
                                obj.insert("type".into(), json!(one));
                            }
                            _ => {
                                obj.insert("type".into(), json!(types));
                            }
                        }
                        // Members may share a value, which `enum` lists once.
                        let mut unique: Vec<Value> = Vec::new();
                        for v in values.iter().map(enum_value_json) {
                            if !unique.contains(&v) {
                                unique.push(v);
                            }
                        }
                        if !unique.is_empty() {
                            obj.insert("enum".into(), Value::Array(unique));
                        }
                    }
                    // A member whose value nestoa cannot compute: listing the
                    // others would reject it, so the constraint is left out.
                    None => {
                        obj.insert("x-unresolved".into(), json!(e.id.sym.to_string()));
                    }
                }
                if let Some(doc) = self.jsdoc(file, e.span) {
                    attach_doc_to_map(&mut obj, &doc);
                }
                Value::Object(obj)
            }
            Symbol::Class(c) => {
                let mut props: IndexMap<String, Value> = IndexMap::new();
                let mut required: Vec<String> = Vec::new();
                // A `class X extends Y` carries Y's members too. Mirror the
                // interface-`extends` handling: emit Y as an allOf branch.
                let mut all_of: Vec<Value> = Vec::new();
                if let Some(super_expr) = &c.super_class {
                    let parent = self
                        .heritage_schema(file, super_expr, c.super_type_params.as_deref())
                        .unwrap_or_else(|| json!({ "x-unresolved": heritage_label(super_expr) }));
                    all_of.push(parent);
                }
                let mut hidden: Vec<String> = Vec::new();
                let mut optional_names: Vec<String> = Vec::new();
                for member in &c.body {
                    let lowered = match member {
                        swc_ecma_ast::ClassMember::ClassProp(p) => {
                            self.class_prop(file, p, &mut hidden)
                        }
                        swc_ecma_ast::ClassMember::Constructor(ctor) => ctor
                            .params
                            .iter()
                            .filter_map(|param| match param {
                                swc_ecma_ast::ParamOrTsParamProp::TsParamProp(pp) => {
                                    self.param_prop(file, pp, &mut hidden)
                                }
                                swc_ecma_ast::ParamOrTsParamProp::Param(_) => None,
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    for (name, schema, optional) in lowered {
                        props.insert(name.clone(), schema);
                        if optional {
                            optional_names.push(name);
                        } else {
                            required.push(name);
                        }
                    }
                }
                // A hidden or optional override hides or relaxes the inherited
                // property too. The parent is inlined only when it declares such
                // a property, so the shared component stays untouched and other
                // subclasses keep their `$ref`.
                if let Some(parent) = all_of.first_mut()
                    && let Some(inherited) = inherited_object(&self.components.schemas, parent)
                {
                    let declares = |k: &String| {
                        inherited
                            .get("properties")
                            .and_then(Value::as_object)
                            .is_some_and(|p| p.contains_key(k))
                    };
                    let requires = |k: &String| {
                        inherited
                            .get("required")
                            .and_then(Value::as_array)
                            .is_some_and(|r| r.iter().any(|v| v.as_str() == Some(k)))
                    };
                    let hide: Vec<String> = hidden.into_iter().filter(declares).collect();
                    let relax: Vec<String> = optional_names.into_iter().filter(requires).collect();
                    if !hide.is_empty() {
                        *parent = self.reshape_object(parent.take(), &ObjectEdit::Omit(hide));
                    }
                    if !relax.is_empty() {
                        *parent = self.reshape_object(parent.take(), &ObjectEdit::Relax(relax));
                    }
                }
                let mut obj = Map::new();
                obj.insert("type".into(), Value::String("object".into()));
                obj.insert(
                    "properties".into(),
                    Value::Object(props.into_iter().collect()),
                );
                if !required.is_empty() {
                    obj.insert(
                        "required".into(),
                        Value::Array(required.into_iter().map(Value::String).collect()),
                    );
                }
                let object_schema = Value::Object(obj);
                let mut schema = if all_of.is_empty() {
                    object_schema
                } else {
                    all_of.push(object_schema);
                    json!({ "allOf": all_of })
                };
                if let Some(doc) = self.jsdoc(file, c.span) {
                    attach_doc(&mut schema, &doc);
                }
                schema
            }
        }
    }
}

/// The decorator's own name, without a namespace (`@ns.Exclude()` -> `Exclude`).
fn decorator_base_name(d: &swc_ecma_ast::Decorator) -> String {
    let name = decorator_name(d);
    name.rsplit('.').next().unwrap_or_default().to_string()
}

/// `@Exclude()` (class-transformer) and `@ApiHideProperty()` (`@nestjs/swagger`)
/// keep a property off the wire, except `@Exclude({ toClassOnly: true })`,
/// which only drops it from incoming payloads (unless `toPlainOnly` is set too).
fn hides_property(d: &swc_ecma_ast::Decorator) -> bool {
    match decorator_base_name(d).as_str() {
        "ApiHideProperty" => true,
        "Exclude" => {
            decorator_option_bool(d, "toClassOnly") != Some(true)
                || decorator_option_bool(d, "toPlainOnly") == Some(true)
        }
        _ => false,
    }
}

/// `@IsOptional()`, `@ApiPropertyOptional()` and `@ApiProperty({ required: false })`.
fn marks_optional(d: &swc_ecma_ast::Decorator) -> bool {
    match decorator_base_name(d).as_str() {
        "IsOptional" | "ApiPropertyOptional" => true,
        "ApiProperty" => decorator_option_bool(d, "required") == Some(false),
        _ => false,
    }
}

/// A boolean literal option of a decorator's first-argument object literal.
fn decorator_option_bool(d: &swc_ecma_ast::Decorator, key: &str) -> Option<bool> {
    let Expr::Call(call) = &*d.expr else {
        return None;
    };
    let Expr::Object(obj) = &*call.args.first()?.expr else {
        return None;
    };
    obj.props.iter().find_map(|p| {
        let swc_ecma_ast::PropOrSpread::Prop(p) = p else {
            return None;
        };
        let swc_ecma_ast::Prop::KeyValue(kv) = &**p else {
            return None;
        };
        if prop_name_key(&kv.key).as_deref() != Some(key) {
            return None;
        }
        match &*kv.value {
            Expr::Lit(Lit::Bool(b)) => Some(b.value),
            _ => None,
        }
    })
}
