use std::collections::{HashMap, HashSet};
use std::path::Path;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use swc_common::{Span, Spanned};
use swc_ecma_ast::{
    TsArrayType, TsEntityName, TsKeywordTypeKind, TsLit, TsType, TsTypeElement, TsTypeLit,
    TsTypeOperatorOp, TsTypeParamInstantiation, TsTypeQueryExpr, TsTypeRef,
    TsUnionOrIntersectionType,
};

use crate::jsdoc::JsDoc;
use crate::symbols::{Project, Symbol, enum_member_values};

mod class;
mod edit;
mod generics;
mod names;
mod optional;
mod union;
mod validators;

use edit::{ObjectEdit, flatten_object, reshape};
pub(crate) use names::number_json;
pub use names::{decorator_name, describe, sanitize_name};
use names::{entity_name, enum_value_json, enum_value_type, property_key, ref_value};
use union::{filter_union, keyword_schema, make_nullable, never_schema, strip_null};
pub(crate) use union::{is_never_schema, wire_schema};

/// Mutable container for the components/schemas section of the OpenAPI doc.
#[derive(Default)]
pub struct ComponentSchemas {
    pub schemas: IndexMap<String, Value>,
    /// Declaration identity (origin file + type name) -> the component name it
    /// was assigned. The same declaration always maps to one component, so a
    /// type referenced from many places is emitted once; a self-reference
    /// hit during lowering finds the in-progress assignment here, which is how
    /// recursive types terminate.
    by_decl: HashMap<(std::path::PathBuf, String), String>,
    /// Declarations lowered in place rather than named, an alias of `void`,
    /// `undefined` or `never`, with their schema: a chain of such aliases
    /// referring to each other more than once is lowered once per alias.
    inlined: HashMap<(std::path::PathBuf, String), Value>,
    /// The same for the instantiations lowered in place (`Identity<void>`).
    inlined_instances: HashMap<InstantiationKey, Value>,
    /// The component names something referred back to while they were
    /// lowered, which have to be registered whatever their schema.
    referred_back: HashSet<String>,
    /// Base (sanitized type) name -> the component names registered under it,
    /// in registration order. Used to detect a same-name collision and to
    /// dedupe a later declaration whose lowered schema is structurally equal to
    /// an earlier sibling.
    by_base: HashMap<String, Vec<String>>,
    /// Every component name currently in use (reserved while lowering, or
    /// committed). Guards against handing out a name that is already taken.
    allocated: HashSet<String>,
    /// Recursive instantiations already lowered, keyed by declaration + the
    /// arguments bound to it. Lives here rather than on `SchemaCtx` because a
    /// context is built per interceptor rewrite: without it, a second route
    /// instantiating `TreeNode<Project>` would lower a duplicate component
    /// under a fresh name instead of reusing the first.
    instantiated: HashMap<InstantiationKey, String>,
    /// The instantiation components something referred back to while they
    /// were lowered. Interceptor output reuses only these: any other
    /// instantiation is inlined there.
    recursive: HashSet<String>,
    /// The defaults being lowered, keyed by declaration, parameter index and
    /// the signature of the arguments bound before it, with the component
    /// name a reference back to that instance reserved. A reference reaching
    /// one of them again (`Link<T, U = Node<T>>`, `Node<T>` holding
    /// `Link<T>`; `A<T = B>`, `B<U = A>`) is the instance in flight.
    defaulting: HashMap<(std::path::PathBuf, String, usize, String), Option<String>>,
    /// The bindings of a reference leaving parameters to their defaults, keyed
    /// by the declaration and the arguments it supplies, so a reference
    /// reached again skips lowering the defaults (which may reach further
    /// defaulted references, exponentially). Keyed by `inline_generics` too,
    /// which decides what the bindings hold.
    by_supplied: HashMap<(bool, InstantiationKey), TypeEnv>,
    /// Property-set edits whose operand was still being lowered: the
    /// component name reserved for the result, the operand, and the edit.
    deferred: Vec<(String, Value, ObjectEdit)>,
    /// The reference to the project type `errorResponses.schema` names, which
    /// every error response uses in place of the built-in body.
    pub error_body: Option<Value>,
}

impl ComponentSchemas {
    /// Apply the property-set edits deferred while their operand was being
    /// lowered, now that every component is complete. One deferred edit may
    /// operate on another's result, so this repeats until nothing changes;
    /// an operand that still cannot be flattened is emitted unchanged.
    pub fn resolve_deferred(&mut self) {
        let mut pending = std::mem::take(&mut self.deferred);
        loop {
            let before = pending.len();
            pending.retain(
                |(name, base, edit)| match reshape(&self.schemas, base, edit) {
                    Some(edited) => {
                        self.schemas.insert(name.clone(), edited);
                        false
                    }
                    None => true,
                },
            );
            if pending.len() == before {
                break;
            }
        }
        for (name, base, _) in pending {
            self.schemas.insert(name, base);
        }
    }

    /// An object-shaped `schema` as one object, its references and `allOf`
    /// branches merged.
    pub fn flatten(&self, schema: &Value) -> Option<Map<String, Value>> {
        flatten_object(&self.schemas, schema, 0)
    }

    /// The schema of property `key` of an object-shaped `schema`.
    pub fn property(&self, schema: &Value, key: &str) -> Option<Value> {
        flatten_object(&self.schemas, schema, 0)?
            .get("properties")?
            .get(key)
            .cloned()
    }

    /// The name of a component `schema` references, directly or through an
    /// `allOf` branch, that is reserved but not yet lowered.
    fn pending_ref(&self, schema: &Value) -> Option<String> {
        if let Some(name) = schema
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/components/schemas/"))
        {
            let pending = self.allocated.contains(name) && !self.schemas.contains_key(name);
            return pending.then(|| name.to_string());
        }
        schema
            .get("allOf")?
            .as_array()?
            .iter()
            .find_map(|branch| self.pending_ref(branch))
    }

    /// Seed a schema under an exact name (used by tests). Production code goes
    /// through `SchemaCtx::component_ref`, which handles naming and dedup.
    #[cfg(test)]
    pub fn insert(&mut self, name: &str, schema: Value) {
        if !self.schemas.contains_key(name) {
            self.schemas.insert(name.to_string(), schema);
        }
    }

    /// Pick an unused component name for a colliding declaration: prefer
    /// `<owner><base>` (the parent-type prefix), falling back to a numeric
    /// suffix if that is somehow taken too.
    fn fresh_name(&self, owner_prefix: &str, base: &str) -> String {
        let candidate = if owner_prefix.is_empty() {
            base.to_string()
        } else {
            format!("{owner_prefix}{base}")
        };
        if !self.allocated.contains(&candidate) {
            return candidate;
        }
        let mut n = 2;
        loop {
            let c = format!("{candidate}{n}");
            if !self.allocated.contains(&c) {
                return c;
            }
            n += 1;
        }
    }
}

/// A generic type parameter bound to a concrete type, carrying the file the
/// concrete type came from so nested references in it resolve in the right
/// scope. Populated by interceptor unification (see `interceptors.rs`).
#[derive(Clone)]
pub struct TypeBinding {
    pub origin_file: std::path::PathBuf,
    pub ty: TsType,
    /// A pre-lowered schema for this parameter. When set, a reference to the
    /// parameter emits this value verbatim instead of re-lowering `ty`. Used by
    /// generic instantiation (`instantiate_generic`), where an argument such as
    /// `Omit<T, ...>` is lowered under the *outer* env before it shadows the
    /// parameter it binds, so the resolved shape is captured eagerly.
    pub resolved: Option<Value>,
    /// Whether the bound type admits `undefined`, decided where the argument
    /// was written. Set alongside `resolved`, whose schema drops `undefined`.
    pub admits_undefined: Option<bool>,
    /// Whether `Awaited<>` of the bound type admits `undefined`, decided
    /// where the argument was written, like `admits_undefined`.
    pub awaited_admits_undefined: Option<bool>,
    /// The bindings `ty` was written under, which decide the two flags above
    /// when they are unset.
    pub scope: Option<std::rc::Rc<TypeEnv>>,
}

/// Map of type-parameter name -> bound concrete type.
pub type TypeEnv = HashMap<String, TypeBinding>;

/// Identity of one generic instantiation: the declaration it expands, plus the
/// lowered shapes bound to its parameters. Two references to the same generic
/// with different arguments are different instantiations.
pub type InstantiationKey = (std::path::PathBuf, String, String);

pub struct SchemaCtx<'a> {
    pub project: &'a Project,
    pub components: &'a mut ComponentSchemas,
    /// Active generic substitutions: an interceptor's bindings, or those of
    /// the generic instantiation being lowered. Owned so it can be temporarily
    /// replaced when instantiating a nested generic type (whose own parameters
    /// shadow the outer ones).
    pub type_env: Option<TypeEnv>,
    /// Inline generic instantiations instead of registering one component per
    /// instantiation. Set by interceptor rewrites, whose output is per route.
    pub inline_generics: bool,
    /// User-configured transparent wrapper types (`Config::passthrough_types`),
    /// each lowered to its first type argument. Extends the built-in passthrough
    /// set (`Promise`, `Observable`, `Partial`, …).
    pub passthrough_types: &'a [String],
    /// Component name of the type whose body is currently being lowered. A
    /// same-named child encountered here is disambiguated by prefixing this
    /// owner's name (`Party` + `Identity` -> `PartyIdentity`). `None` at the
    /// top level (route bodies/responses), so the first type keeps its bare name.
    pub current_owner: Option<String>,
    /// The instantiations `instantiate_generic` is currently lowering, outermost
    /// first: the identity, the component name to build if it is ever referred
    /// back to, and that name once allocated. Allocating lazily keeps a
    /// declaration that never refers to itself inlined whole. Arguments are
    /// lowered before an entry is pushed, so a finite nesting (`Box<Box<T>>`)
    /// completes and pops before the outer level pushes, and is never mistaken
    /// for recursion.
    pub instantiating: Vec<(InstantiationKey, String, Option<String>)>,
}

impl<'a> SchemaCtx<'a> {
    pub fn ts_type_to_schema(&mut self, file: &Path, ty: &TsType) -> Value {
        match ty {
            TsType::TsKeywordType(k) if k.kind == TsKeywordTypeKind::TsSymbolKeyword => {
                self.unsupported(file, ty, "symbol")
            }
            TsType::TsKeywordType(k) => keyword_schema(k.kind),
            TsType::TsLitType(l) => match &l.lit {
                TsLit::Str(s) => {
                    json!({ "type": "string", "enum": [s.value.to_string_lossy().into_owned()] })
                }
                TsLit::Number(n) => json!({ "type": "number", "enum": [number_json(n.value)] }),
                TsLit::Bool(b) => json!({ "type": "boolean", "enum": [b.value] }),
                // A template literal type is a string whose pattern is not kept.
                TsLit::Tpl(_) => {
                    let mut schema = self.unsupported(file, ty, "template literal");
                    schema["type"] = json!("string");
                    schema
                }
                TsLit::BigInt(_) => self.unsupported(file, ty, "bigint literal"),
            },
            TsType::TsArrayType(TsArrayType { elem_type, .. }) => json!({
                "type": "array",
                "items": self.nested_schema(file, elem_type),
            }),
            TsType::TsTupleType(t) => {
                let mut prefix = Vec::new();
                let mut tail = Value::Bool(false);
                for (i, e) in t.elem_types.iter().enumerate() {
                    // `...R`, or `...name: R` where swc puts the rest on the label.
                    let rest = match (&*e.ty, &e.label) {
                        (TsType::TsRestType(r), _) => Some(&*r.type_ann),
                        (ty, Some(swc_ecma_ast::Pat::Rest(_))) => Some(ty),
                        _ => None,
                    };
                    match rest {
                        Some(operand) if i + 1 == t.elem_types.len() => {
                            let lowered = self.ts_type_to_schema(file, operand);
                            let (more, rest_tail) = spread_elements(
                                &self.components.schemas,
                                lowered,
                            )
                            .unwrap_or_else(|| {
                                (Vec::new(), self.unsupported(file, operand, "rest element"))
                            });
                            prefix.extend(more.into_iter().map(wire_schema));
                            tail = match rest_tail {
                                tail if is_never_schema(&tail) => Value::Bool(false),
                                tail => wire_schema(tail),
                            };
                        }
                        Some(_) => {
                            let mut schema = self.unsupported(file, ty, "tuple");
                            schema["type"] = json!("array");
                            schema["items"] = json!({});
                            return schema;
                        }
                        None => prefix.push(self.nested_schema(file, &e.ty)),
                    }
                }
                tuple_schema(prefix, tail)
            }
            // `[a, b?]`: positions are never required, so `b?` is just `b`.
            TsType::TsOptionalType(o) => self.ts_type_to_schema(file, &o.type_ann),
            TsType::TsUnionOrIntersectionType(uoi) => self.uoi_schema(file, uoi),
            TsType::TsTypeRef(r) => self.type_ref_schema(file, r),
            TsType::TsTypeLit(lit) => self.type_lit_schema(file, lit),
            TsType::TsParenthesizedType(p) => self.ts_type_to_schema(file, &p.type_ann),
            TsType::TsTypeOperator(op) if op.op == TsTypeOperatorOp::ReadOnly => {
                self.ts_type_to_schema(file, &op.type_ann)
            }
            TsType::TsTypeOperator(op) if op.op == TsTypeOperatorOp::KeyOf => self
                .keyof_schema(file, &op.type_ann)
                .unwrap_or_else(|| self.unsupported(file, ty, "keyof")),
            TsType::TsTypeOperator(_) => self.unsupported(file, ty, "unique"),
            TsType::TsIndexedAccessType(ia) => self
                .indexed_access_schema(file, &ia.obj_type, &ia.index_type)
                .unwrap_or_else(|| self.unsupported(file, ty, "indexed access")),
            TsType::TsMappedType(_) => self.unsupported(file, ty, "mapped type"),
            TsType::TsConditionalType(_) => self.unsupported(file, ty, "conditional type"),
            TsType::TsInferType(_) => self.unsupported(file, ty, "infer"),
            TsType::TsTypeQuery(_) => self.unsupported(file, ty, "typeof"),
            TsType::TsImportType(_) => self.unsupported(file, ty, "import type"),
            TsType::TsRestType(_) => self.unsupported(file, ty, "rest element"),
            TsType::TsThisType(_) => self.unsupported(file, ty, "this"),
            TsType::TsFnOrConstructorType(_) => self.unsupported(file, ty, "function"),
            TsType::TsTypePredicate(_) => self.unsupported(file, ty, "type predicate"),
        }
    }

    /// `keyof typeof SomeEnum`: the enum's member names. Any other `keyof` is
    /// `None`: an object's `properties` leave out its index signatures, so its
    /// key set cannot be read off its schema.
    fn keyof_schema(&self, file: &Path, operand: &TsType) -> Option<Value> {
        let TsType::TsTypeQuery(q) = operand else {
            return None;
        };
        let TsTypeQueryExpr::TsEntityName(TsEntityName::Ident(id)) = &q.expr_name else {
            return None;
        };
        let (_, Symbol::Enum(e)) = self.project.resolve(file, id.sym.as_ref())? else {
            return None;
        };
        let names: Vec<String> = enum_member_values(&e).into_iter().map(|(n, _)| n).collect();
        Some(if names.is_empty() {
            json!({ "not": {} })
        } else {
            json!({ "type": "string", "enum": names })
        })
    }

    /// `X['k']`: the schema of property `k` of an object-shaped `X`.
    fn indexed_access_schema(
        &mut self,
        file: &Path,
        obj: &TsType,
        index: &TsType,
    ) -> Option<Value> {
        let [key] = self.string_union_keys(file, index, 0)?.try_into().ok()?;
        let schema = self.ts_type_to_schema(file, obj);
        let mut obj = flatten_object(&self.components.schemas, &schema, 0)?;
        obj.get_mut("properties")?.as_object_mut()?.remove(&key)
    }

    fn jsdoc(&self, file: &Path, span: Span) -> Option<JsDoc> {
        self.project.files.get(file)?.docs.jsdoc(span.lo)
    }

    /// A type form nestoa does not lower, marked with its source text (or
    /// `kind` when the source is not at hand) so the gap stays visible.
    fn unsupported(&self, file: &Path, ty: &TsType, kind: &str) -> Value {
        let span = ty.span();
        let text = self.project.files.get(file).and_then(|f| f.text(span));
        json!({ "x-unresolved": text.unwrap_or_else(|| kind.to_string()) })
    }

    fn uoi_schema(&mut self, file: &Path, uoi: &TsUnionOrIntersectionType) -> Value {
        match uoi {
            TsUnionOrIntersectionType::TsUnionType(u) => {
                let parts: Vec<Value> = u
                    .types
                    .iter()
                    .map(|t| self.ts_type_to_schema(file, t))
                    .collect();
                let nullable = parts.iter().any(|p| {
                    p.get("type").and_then(|t| t.as_str()) == Some("null")
                        || matches!(
                            p.get("enum"),
                            Some(Value::Array(a)) if a.iter().any(|v| v.is_null()),
                        )
                });
                let all_never = parts.iter().all(is_never_schema);
                let all_placeholders = parts.iter().all(|p| p.is_null() || is_never_schema(p));
                // Drop the members with no wire representation: the `null` branch
                // (folded into `nullable` above), `never`, and the placeholder
                // `void`/`undefined` lower to — a `T | undefined` property is
                // already expressed by leaving it out of `required`.
                let non_null: Vec<Value> = parts
                    .into_iter()
                    .filter(|p| {
                        p.is_object()
                            && !is_never_schema(p)
                            && p.get("type").and_then(|t| t.as_str()) != Some("null")
                    })
                    .collect();
                let schema = if non_null.is_empty() {
                    return if nullable {
                        json!({ "type": "null" })
                    } else if all_never {
                        never_schema()
                    } else if all_placeholders {
                        Value::Null
                    } else {
                        json!({})
                    };
                } else if non_null.len() == 1 {
                    non_null.into_iter().next().unwrap()
                } else if non_null
                    .iter()
                    .all(|s| s.get("enum").is_some() && s.get("type") == non_null[0].get("type"))
                {
                    // Merge string literals into a single enum
                    let merged: Vec<Value> = non_null
                        .iter()
                        .flat_map(|s| {
                            s.get("enum")
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default()
                        })
                        .collect();
                    let mut out = Map::new();
                    if let Some(t) = non_null[0].get("type") {
                        out.insert("type".into(), t.clone());
                    }
                    out.insert("enum".into(), Value::Array(merged));
                    Value::Object(out)
                } else {
                    json!({ "anyOf": non_null })
                };
                if nullable {
                    make_nullable(schema)
                } else {
                    schema
                }
            }
            TsUnionOrIntersectionType::TsIntersectionType(it) => {
                let parts: Vec<Value> = it
                    .types
                    .iter()
                    .map(|t| self.nested_schema(file, t))
                    .collect();
                json!({ "allOf": parts })
            }
        }
    }

    fn type_ref_schema(&mut self, file: &Path, r: &TsTypeRef) -> Value {
        // Qualified name like `FileState.OK` — resolve to the literal value of the enum member.
        if let TsEntityName::TsQualifiedName(q) = &r.type_name {
            let parent = entity_name(&q.left);
            let member = q.right.sym.to_string();
            if let Some((_, Symbol::Enum(e))) = self.project.resolve(file, &parent)
                && let Some((_, value)) = enum_member_values(&e)
                    .into_iter()
                    .find(|(name, _)| *name == member)
            {
                return match value {
                    Some(v) => {
                        json!({ "type": enum_value_type(&v), "enum": [enum_value_json(&v)] })
                    }
                    None => json!({ "x-unresolved": format!("{parent}.{member}") }),
                };
            }
            // Namespace-qualified type, e.g. `Enums.AccountType` where `Enums`
            // is a TS namespace (`import * as Enums` / `export * as Enums`).
            if let Some((decl_file, sym)) = self
                .project
                .resolve_namespace_member(file, &parent, &member)
            {
                return self.declaration_ref(
                    file,
                    &decl_file,
                    &member,
                    &sym,
                    r.type_params.as_deref(),
                );
            }
            // Unknown — fall through and return placeholder.
            return json!({ "x-unresolved": format!("{}.{}", parent, member) });
        }
        let name = entity_name(&r.type_name);
        // Generic substitution: a bare reference to a bound interceptor type
        // parameter (e.g. `T`) lowers to the bound concrete type, resolved in
        // the file that type came from, under the bindings in effect where it
        // was written: none for the handler's type, an earlier interceptor's
        // for a chained one. Never the current env, which would loop on a
        // parameter bound to a type of the same name.
        if r.type_params.is_none()
            && let Some(binding) = self
                .type_env
                .as_ref()
                .and_then(|env| env.get(&name))
                .cloned()
        {
            // Instantiation captured a pre-lowered shape — emit it directly.
            if let Some(resolved) = binding.resolved {
                return resolved;
            }
            let saved = std::mem::replace(&mut self.type_env, binding.scope.as_deref().cloned());
            let schema = self.ts_type_to_schema(&binding.origin_file, &binding.ty);
            self.type_env = saved;
            return schema;
        }
        // User-configured transparent wrappers: lower to the first type argument
        // (a bare reference with no args lowers as the wrapper name itself).
        if self.passthrough_types.iter().any(|t| t == &name)
            && let Some(args) = &r.type_params
            && let Some(first) = args.params.first()
        {
            return self.ts_type_to_schema(file, first);
        }
        // Built-in generic handling. The newer built-ins give way to a project
        // declaration of the same name (`class Set<T>`).
        let shadowed = matches!(
            name.as_str(),
            "Awaited" | "Set" | "ReadonlySet" | "Map" | "ReadonlyMap"
        ) && self.project.resolve(file, &name).is_some();
        match if shadowed { "" } else { name.as_str() } {
            "Promise" | "Observable" | "Awaited" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    return self.ts_type_to_schema(file, first);
                }
                return json!({});
            }
            "Array" | "ReadonlyArray" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    return json!({ "type": "array", "items": self.nested_schema(file, first) });
                }
                return json!({ "type": "array" });
            }
            "Partial" | "Required" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    let base = self.ts_type_to_schema(file, first);
                    let edit = if name == "Partial" {
                        ObjectEdit::AllOptional
                    } else {
                        ObjectEdit::AllRequired
                    };
                    return self.reshape_object(base, &edit);
                }
            }
            "Readonly" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    return self.ts_type_to_schema(file, first);
                }
            }
            "NonNullable" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    let schema = self.ts_type_to_schema(file, first);
                    return strip_null(&self.components.schemas, schema);
                }
            }
            "Set" | "ReadonlySet" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    return json!({
                        "type": "array",
                        "items": self.nested_schema(file, first),
                        "uniqueItems": true,
                    });
                }
            }
            "Map" | "ReadonlyMap" => {
                if let Some(args) = &r.type_params
                    && let Some(value_t) = args.params.get(1)
                {
                    return json!({
                        "type": "object",
                        "additionalProperties": self.nested_schema(file, value_t),
                    });
                }
            }
            "Omit" | "Pick" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    let base = self.ts_type_to_schema(file, first);
                    let Some(keys) = args
                        .params
                        .get(1)
                        .and_then(|k| self.string_union_keys(file, k, 0))
                    else {
                        return json!({ "x-unresolved": format!("{name}<…>") });
                    };
                    let edit = if name == "Omit" {
                        ObjectEdit::Omit(keys)
                    } else {
                        ObjectEdit::Pick(keys)
                    };
                    return self.reshape_object(base, &edit);
                }
            }
            "Exclude" | "Extract" => {
                if let Some(args) = &r.type_params
                    && let [from, filter] = args.params.as_slice()
                {
                    let from = self.ts_type_to_schema(file, from);
                    let filter = self.ts_type_to_schema(file, filter);
                    return filter_union(
                        &self.components.schemas,
                        from,
                        &filter,
                        name == "Extract",
                    )
                    .unwrap_or_else(|| json!({ "x-unresolved": format!("{name}<…>") }));
                }
            }
            "Record" => {
                if let Some(args) = &r.type_params
                    && let [key_t, value_t] = args.params.as_slice()
                {
                    let value = self.nested_schema(file, value_t);
                    if let Some(keys) = self.string_union_keys(file, key_t, 0) {
                        let props: Map<String, Value> =
                            keys.iter().map(|k| (k.clone(), value.clone())).collect();
                        let mut record = json!({ "type": "object", "properties": props });
                        if !self.admits_undefined(file, value_t, 0) {
                            record["required"] = json!(keys);
                        }
                        return record;
                    }
                    return json!({
                        "type": "object",
                        "additionalProperties": value,
                    });
                }
                return json!({ "type": "object" });
            }
            "Date" => return json!({ "type": "string", "format": "date-time" }),
            "ObjectId" | "Buffer" => return json!({ "type": "string" }),
            _ => {}
        }

        // Resolve to a project symbol.
        if let Some((decl_file, sym)) = self.project.resolve(file, &name) {
            return self.declaration_ref(file, &decl_file, &name, &sym, r.type_params.as_deref());
        }
        // Unknown — leave a permissive placeholder annotated with the name.
        json!({ "x-unresolved": name })
    }

    /// Resolve a bare type name (written as it would appear in source, looked
    /// up against `file`'s imports) into a schema, registering it as a reusable
    /// component. An unresolvable name yields an `x-unresolved` placeholder,
    /// exactly as an unresolved `TsTypeRef` would. Used by `@route-mapping`,
    /// where the type is named in JSDoc rather than in the AST.
    pub fn named_type_to_schema(&mut self, file: &Path, type_name: &str) -> Value {
        if let Some((decl_file, sym)) = self.project.resolve(file, type_name) {
            self.declaration_ref(file, &decl_file, type_name, &sym, None)
        } else {
            json!({ "x-unresolved": type_name })
        }
    }

    /// A reference to a project declaration, written in `file` with `args`. A
    /// generic declaration is instantiated with the arguments, its defaults
    /// filling the missing ones; a reference that binds none of its parameters
    /// (no arguments, no defaults) is a plain `component_ref`.
    fn declaration_ref(
        &mut self,
        file: &Path,
        decl_file: &Path,
        type_name: &str,
        sym: &Symbol,
        args: Option<&TsTypeParamInstantiation>,
    ) -> Value {
        let args: Vec<&TsType> = args
            .map(|a| a.params.iter().map(|p| &**p).collect())
            .unwrap_or_default();
        self.instantiate_generic(file, decl_file, type_name, sym, &args)
            .unwrap_or_else(|| self.component_ref(decl_file, type_name, sym))
    }

    /// Resolve a reference to a named project type into a `$ref`, registering
    /// the type as a reusable component on first encounter.
    ///
    /// Naming rules:
    /// - The same declaration (same origin file + type name) is always emitted
    ///   as one component, regardless of how many places reference it.
    /// - The first declaration to claim a given base name keeps it bare.
    /// - A *different* declaration that wants an already-taken base name is
    ///   either deduped against a structurally-equal sibling, or — when its
    ///   shape differs — registered under a fresh name prefixed with the
    ///   enclosing type's name (`Party` + `Identity` -> `PartyIdentity`).
    ///
    /// A declaration is identified by its own name, so references through
    /// different import aliases share one component; it is *named* after the
    /// first reference, keeping an alias chosen to tell same-named declarations
    /// apart (`Account as MastercardAccount`).
    fn component_ref(&mut self, decl_file: &Path, type_name: &str, sym: &Symbol) -> Value {
        let key = (decl_file.to_path_buf(), sym.name());
        // Already assigned: a repeat reference, or an in-progress recursion
        // that must resolve to the name reserved below.
        if let Some(schema) = self.components.inlined.get(&key) {
            return schema.clone();
        }
        if let Some(name) = self.components.by_decl.get(&key) {
            if !self.components.schemas.contains_key(name) {
                self.components.referred_back.insert(name.clone());
            }
            return ref_value(name);
        }
        let base = sanitize_name(type_name);
        // First declaration to claim this base keeps it bare; a later, distinct
        // one is disambiguated with its owner's name.
        let provisional = if self.components.allocated.contains(&base) {
            let owner = self
                .current_owner
                .clone()
                .map(|o| sanitize_name(&o))
                .unwrap_or_default();
            self.components.fresh_name(&owner, &base)
        } else {
            base.clone()
        };
        // Reserve and record the assignment *before* lowering, so a self
        // reference inside the body resolves back to this name.
        self.components.allocated.insert(provisional.clone());
        self.components
            .by_decl
            .insert(key.clone(), provisional.clone());
        // Lower with this type as the owner, so a same-named child is prefixed
        // by *this* type's name rather than an outer one.
        // A shared component never depends on where it is first reached: the
        // bindings in scope there belong to the referencing body, and may
        // shadow names the declaration uses (`interface Box<Item>`).
        let saved_owner = self.current_owner.replace(provisional.clone());
        let saved_env = self.type_env.take();
        let saved_inline = std::mem::replace(&mut self.inline_generics, false);
        let schema = self.symbol_to_schema(decl_file, sym);
        self.current_owner = saved_owner;
        self.type_env = saved_env;
        self.inline_generics = saved_inline;
        // An alias of `void`/`undefined` (`type NoContent = void`) or `never`
        // is not named: each reference lowers as the keyword would, so that a
        // union drops it and a response is left out.
        let in_place = schema.is_null() || is_never_schema(&schema);
        if in_place && !self.components.referred_back.contains(&provisional) {
            self.components.allocated.remove(&provisional);
            self.components.by_decl.remove(&key);
            self.components.inlined.insert(key, schema.clone());
            return schema;
        }
        let schema = wire_schema(schema);
        // A collision (provisional != base) may still be a duplicate: reuse an
        // earlier sibling with an identical shape instead of adding a copy.
        // Not one referred back to: those references hold the provisional name.
        if provisional != base
            && !self.components.referred_back.contains(&provisional)
            && let Some(siblings) = self.components.by_base.get(&base).cloned()
        {
            for existing in siblings {
                if self.components.schemas.get(&existing) == Some(&schema) {
                    self.components.allocated.remove(&provisional);
                    self.components.by_decl.insert(key, existing.clone());
                    return ref_value(&existing);
                }
            }
        }
        self.components.schemas.insert(provisional.clone(), schema);
        self.components
            .by_base
            .entry(base)
            .or_default()
            .push(provisional.clone());
        ref_value(&provisional)
    }

    fn type_lit_schema(&mut self, file: &Path, lit: &TsTypeLit) -> Value {
        let mut props: IndexMap<String, Value> = IndexMap::new();
        let mut required: Vec<String> = Vec::new();
        for el in &lit.members {
            if let TsTypeElement::TsPropertySignature(p) = el {
                let Some(name) = property_key(&p.key) else {
                    continue;
                };
                // `@internal`/`@private` members never reach the wire.
                if self.jsdoc(file, p.span).is_some_and(|d| d.internal) {
                    continue;
                }
                let schema = p
                    .type_ann
                    .as_ref()
                    .map(|t| self.nested_schema(file, &t.type_ann))
                    .unwrap_or_else(|| json!({}));
                props.insert(name.clone(), schema);
                if !p.optional
                    && !p
                        .type_ann
                        .as_ref()
                        .is_some_and(|t| self.admits_undefined(file, &t.type_ann, 0))
                {
                    required.push(name);
                }
            }
        }
        let mut out = Map::new();
        out.insert("type".into(), Value::String("object".into()));
        out.insert(
            "properties".into(),
            Value::Object(props.into_iter().collect()),
        );
        if !required.is_empty() {
            out.insert(
                "required".into(),
                Value::Array(required.into_iter().map(Value::String).collect()),
            );
        }
        Value::Object(out)
    }

    /// The schema of `ty` where the document needs one: a property, an
    /// element, a map value or a conjunct.
    fn nested_schema(&mut self, file: &Path, ty: &TsType) -> Value {
        wire_schema(self.ts_type_to_schema(file, ty))
    }
}

/// A tuple from its fixed positions and the schema of every later one
/// (`false` for a closed tuple). `prefixItems` must not be empty, so a tuple
/// without fixed positions is a plain array, and `[]` admits no element.
fn tuple_schema(prefix: Vec<Value>, tail: Value) -> Value {
    match (prefix.is_empty(), tail) {
        (true, Value::Bool(false)) => json!({ "type": "array", "items": {}, "maxItems": 0 }),
        (true, tail) => json!({ "type": "array", "items": tail }),
        (false, tail) => json!({ "type": "array", "prefixItems": prefix, "items": tail }),
    }
}

/// What a tuple's rest element `...R` adds: the fixed positions of a spread
/// tuple, and the schema of the positions after them. An `x-unresolved` rest
/// is kept as that schema so the gap stays visible; `None` for a rest that is
/// not an array, such as a union of them.
fn spread_elements(schemas: &IndexMap<String, Value>, rest: Value) -> Option<(Vec<Value>, Value)> {
    const MAX_DEPTH: usize = 16;
    let mut rest = rest;
    for _ in 0..MAX_DEPTH {
        match rest
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/components/schemas/"))
            .and_then(|name| schemas.get(name))
        {
            Some(target) => rest = target.clone(),
            None => break,
        }
    }
    // Only the marker: a spread unresolved tuple's own `type: array` would
    // otherwise require every remaining element to be an array.
    if let Some(marker) = rest.get("x-unresolved") {
        return Some((Vec::new(), json!({ "x-unresolved": marker })));
    }
    if rest.get("type") != Some(&json!("array")) {
        return None;
    }
    // `[]`, which `tuple_schema` writes with `maxItems: 0` rather than `items`.
    if rest.get("maxItems") == Some(&json!(0)) {
        return Some((Vec::new(), Value::Bool(false)));
    }
    let prefix = match rest.get("prefixItems") {
        Some(Value::Array(p)) => p.clone(),
        _ => Vec::new(),
    };
    let tail = rest.get("items").cloned().unwrap_or_else(|| json!({}));
    Some((prefix, tail))
}

#[cfg(test)]
mod tests;
