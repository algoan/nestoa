use std::collections::{HashMap, HashSet};
use std::path::Path;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use swc_common::{Span, Spanned};
use swc_ecma_ast::{
    Expr, Lit, TsArrayType, TsEntityName, TsKeywordTypeKind, TsLit, TsType, TsTypeElement,
    TsTypeLit, TsTypeOperatorOp, TsTypeParamInstantiation, TsTypeQueryExpr, TsTypeRef,
    TsUnionOrIntersectionType,
};

use crate::jsdoc::JsDoc;
use crate::symbols::{EnumValue, Project, Symbol, enum_member_values};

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

/// How deep one declaration may be re-instantiated with *fresh* arguments
/// before the expansion is folded back onto the instance already in flight.
/// A type that refers to itself with different arguments is not recursive and
/// must be lowered on its own — `Pair<A>` holding `other: Pair<string>` — but a
/// polymorphically recursive one (`Nest<T>` holding `Nest<Nest<T>>`) produces a
/// fresh binding at every level and would never stop. Real DTOs nest a handful
/// of levels at most, so the bound only ever bites on the pathological case.
const MAX_INSTANTIATION_DEPTH: usize = 4;

/// Identity of one generic instantiation: the declaration it expands, plus the
/// lowered shapes bound to its parameters. Two references to the same generic
/// with different arguments are different instantiations.
pub type InstantiationKey = (std::path::PathBuf, String, String);

/// Build an `InstantiationKey`, signing the bindings by their lowered schemas so
/// the identity follows the concrete shape rather than how it was spelled.
fn instantiation_key(
    decl_file: &Path,
    type_name: &str,
    params: &[String],
    env: &TypeEnv,
) -> InstantiationKey {
    let sig: Vec<(&Value, Option<bool>, Option<bool>)> = params
        .iter()
        .filter_map(|p| {
            let binding = env.get(p)?;
            Some((
                binding.resolved.as_ref()?,
                binding.admits_undefined,
                binding.awaited_admits_undefined,
            ))
        })
        .collect();
    (
        decl_file.to_path_buf(),
        type_name.to_string(),
        serde_json::to_string(&sig).unwrap_or_default(),
    )
}

/// Name an instantiation after what its arguments resolved to
/// (`TreeNode` + `Project` -> `TreeNodeProject`, `Box<string[]>` ->
/// `BoxStringArray`), so sibling instantiations read apart instead of
/// colliding on a numeric suffix.
/// Only the arguments written count: defaulted ones would repeat, at every
/// level, the names of the defaults' own instantiations. A suffix too long to
/// read is dropped for a numeric one.
fn instantiation_suffix(params: &[String], env: &TypeEnv) -> String {
    const MAX_SUFFIX_LEN: usize = 64;
    let suffix: String = params
        .iter()
        .filter_map(|p| argument_label(env.get(p)?.resolved.as_ref()?))
        .collect();
    if suffix.len() > MAX_SUFFIX_LEN {
        String::new()
    } else {
        suffix
    }
}

/// A name for a lowered type argument: the component it references, a
/// primitive type, or an array of either. `None` for any other shape.
fn argument_label(schema: &Value) -> Option<String> {
    if let Some(r) = schema.get("$ref") {
        return Some(sanitize_name(r.as_str()?.rsplit('/').next()?));
    }
    let obj = schema.as_object()?;
    match obj.get("type")?.as_str()? {
        "array" if obj.len() == 2 => Some(format!("{}Array", argument_label(obj.get("items")?)?)),
        "string"
            if obj.get("format").and_then(Value::as_str) == Some("date-time") && obj.len() == 2 =>
        {
            Some("Date".into())
        }
        t @ ("string" | "number" | "integer" | "boolean") if obj.len() == 1 => {
            let mut label = t.to_string();
            label[..1].make_ascii_uppercase();
            Some(label)
        }
        _ => None,
    }
}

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

    /// Instantiate a generic project type reference (`Name<Arg1, ...>`) by
    /// binding the declaration's own type parameters to the supplied
    /// arguments, or to their defaults. Returns `None` when this binds nothing:
    /// a non-generic declaration, or a bare reference to a generic one without
    /// defaults, which keeps its shared `$ref`.
    ///
    /// Each argument is lowered eagerly under the *current* env before the new
    /// bindings take effect, so an argument that references an outer parameter
    /// (`Omit<T, ...>` where `T` is bound by an interceptor) resolves in the
    /// scope it was written in even though the callee reuses the name `T` for
    /// its own parameter. A default is lowered in the declaration's scope,
    /// under the parameters bound before it. The body is then lowered under
    /// only the fresh bindings, as one component per distinct binding
    /// (`Page<Book>` -> `PageBook`), or inlined under `inline_generics`. A
    /// declaration that reaches itself cannot be inlined finitely, so it is a
    /// component either way.
    fn instantiate_generic(
        &mut self,
        file: &Path,
        decl_file: &Path,
        type_name: &str,
        sym: &Symbol,
        args: &[&TsType],
    ) -> Option<Value> {
        let declared = generic_params(sym);
        let params: Vec<String> = declared.iter().map(|(p, _)| p.clone()).collect();
        // Arguments are lowered in the *caller's* scope, before this
        // declaration is marked active: they belong to the reference site, not
        // to the body about to be expanded. Marking first would read a finite
        // nesting like `Box<Box<T>>` as recursion and leave the inner
        // argument's own parameter unbound.
        let mut new_env: TypeEnv = HashMap::new();
        // Names references back to this instance reserved while its defaults
        // were lowered.
        let mut closed: Vec<String> = Vec::new();
        let mut supplied: Option<(bool, InstantiationKey)> = None;
        for (i, (param, default)) in declared.iter().enumerate() {
            let defaulted = args.get(i).is_none();
            let default_key = defaulted.then(|| {
                let sig = instantiation_key(decl_file, &sym.name(), &params[..i], &new_env).2;
                (decl_file.to_path_buf(), sym.name(), i, sig)
            });
            if let Some(default_key) = &default_key
                && let Some(closing) = self.close_default_cycle(
                    default_key,
                    type_name,
                    &params[..args.len()],
                    &new_env,
                )
            {
                return closing;
            }
            if i == args.len() {
                let key = (
                    self.inline_generics,
                    instantiation_key(decl_file, &sym.name(), &params[..i], &new_env),
                );
                if let Some(env) = self.components.by_supplied.get(&key) {
                    new_env = env.clone();
                    break;
                }
                supplied = Some(key);
            }
            let (origin, arg) = match (args.get(i), default) {
                (Some(arg), _) => (file, *arg),
                (None, Some(default)) => (decl_file, &**default),
                (None, None) => continue,
            };
            let caller_env = defaulted.then(|| self.type_env.replace(new_env.clone()));
            if let Some(default_key) = &default_key {
                self.components.defaulting.insert(default_key.clone(), None);
            }
            let resolved = self.ts_type_to_schema(origin, arg);
            let admits_undefined = self.admits_undefined(origin, arg, 0);
            let awaited = self.awaited_admits_undefined(self.type_env.as_ref(), origin, arg, 0);
            if let Some(default_key) = &default_key
                && let Some(Some(name)) = self.components.defaulting.remove(default_key)
            {
                closed.push(name);
            }
            if let Some(env) = caller_env {
                self.type_env = env;
            }
            new_env.insert(
                param.clone(),
                TypeBinding {
                    origin_file: origin.to_path_buf(),
                    ty: arg.clone(),
                    resolved: Some(resolved),
                    admits_undefined: Some(admits_undefined),
                    awaited_admits_undefined: Some(awaited),
                    scope: None,
                },
            );
        }
        if new_env.is_empty() {
            return None;
        }
        if let Some(supplied) = supplied {
            self.components
                .by_supplied
                .insert(supplied, new_env.clone());
        }
        let key = instantiation_key(decl_file, &sym.name(), &params, &new_env);
        if let Some(name) = closed.first() {
            let hint = name.clone();
            return Some(self.lower_instance(decl_file, sym, key, hint, new_env, &closed));
        }
        if let Some(schema) = self.components.inlined_instances.get(&key) {
            return Some(schema.clone());
        }
        // Already lowered as a component — by an earlier route, or an earlier
        // field of this one — so reuse it rather than lowering a duplicate
        // under a fresh name.
        if let Some(name) = self.components.instantiated.get(&key)
            && (!self.inline_generics || self.components.recursive.contains(name))
        {
            return Some(ref_value(name));
        }
        // The same declaration bound to the same arguments, still in flight:
        // genuine recursion, with no finite inlining. Point at the instance
        // already being lowered.
        if let Some(i) = self.instantiating.iter().position(|(k, ..)| *k == key) {
            return Some(ref_value(&self.refer_back(i)));
        }
        // A *different* binding of a declaration in flight is not recursion —
        // `Pair<Project>` holding `other: Pair<string>` — so it is lowered on
        // its own and keeps its own argument. Only a declaration that keeps
        // producing fresh bindings fails to terminate that way, so past
        // `MAX_INSTANTIATION_DEPTH` the expansion folds onto the outermost
        // instance of it in flight.
        let deep = self
            .instantiating
            .iter()
            .filter(|(k, ..)| (&k.0, &k.1) == (&key.0, &key.1))
            .count()
            >= MAX_INSTANTIATION_DEPTH;
        if deep
            && let Some(i) = self
                .instantiating
                .iter()
                .position(|(k, ..)| (&k.0, &k.1) == (&key.0, &key.1))
        {
            return Some(ref_value(&self.refer_back(i)));
        }
        // The name this instance would take if something refers back to it,
        // built from its own arguments so the component is named after what it
        // actually holds.
        let hint = format!(
            "{}{}",
            sanitize_name(type_name),
            instantiation_suffix(&params[..args.len().min(params.len())], &new_env)
        );
        Some(self.lower_instance(decl_file, sym, key, hint, new_env, &[]))
    }

    /// Whether a reference reaches a default that is already being lowered
    /// with the same arguments bound before it (`default_key`, see
    /// `ComponentSchemas::defaulting`): `None` if not, else what the
    /// reference lowers to. Past `MAX_INSTANTIATION_DEPTH` defaults of one
    /// parameter in flight with fresh arguments, it is a plain component
    /// (`Some(None)`), so a default that keeps growing its arguments stops.
    fn close_default_cycle(
        &mut self,
        default_key: &(std::path::PathBuf, String, usize, String),
        type_name: &str,
        written: &[String],
        env: &TypeEnv,
    ) -> Option<Option<Value>> {
        let Some(reserved) = self.components.defaulting.get(default_key).cloned() else {
            let (file, name, i, _) = default_key;
            let in_flight = self
                .components
                .defaulting
                .keys()
                .filter(|(f, n, j, _)| (f, n, j) == (file, name, i))
                .count();
            return (in_flight >= MAX_INSTANTIATION_DEPTH).then_some(None);
        };
        let name = reserved.unwrap_or_else(|| {
            let hint = format!(
                "{}{}",
                sanitize_name(type_name),
                instantiation_suffix(written, env)
            );
            let name = self.components.fresh_name("", &hint);
            self.components.allocated.insert(name.clone());
            self.components.recursive.insert(name.clone());
            self.components
                .defaulting
                .insert(default_key.clone(), Some(name.clone()));
            name
        });
        Some(Some(ref_value(&name)))
    }

    /// Lower the body of an instantiation under `env`. `closed` holds the
    /// names references back to it already reserved: the first names the
    /// component, the others point at it.
    fn lower_instance(
        &mut self,
        decl_file: &Path,
        sym: &Symbol,
        key: InstantiationKey,
        hint: String,
        env: TypeEnv,
        closed: &[String],
    ) -> Value {
        self.instantiating
            .push((key.clone(), hint, closed.first().cloned()));
        if !self.inline_generics {
            self.reserve_instantiation_name(self.instantiating.len() - 1);
        }
        let owner = self
            .instantiating
            .last()
            .and_then(|(_, _, name)| name.clone());
        let saved_owner = match owner {
            Some(name) => self.current_owner.replace(name),
            None => self.current_owner.clone(),
        };
        let saved = self.type_env.replace(env);
        let schema = self.symbol_to_schema(decl_file, sym);
        self.type_env = saved;
        self.current_owner = saved_owner;
        // Under `inline_generics`, a name is present only if something referred
        // back to this instance. Registering the finished schema under it makes
        // every level of the recursion share one component, and recording the
        // instantiation makes a later route binding the same arguments reuse it.
        let (_, _, name) = self.instantiating.pop().expect("instantiation in flight");
        // A `void` or `never` instantiation (`Identity<void>`) is not named,
        // as for an alias of the keyword.
        let in_place = schema.is_null() || is_never_schema(&schema);
        match name {
            Some(name) if in_place && !self.components.recursive.contains(&name) => {
                self.components.allocated.remove(&name);
                self.components
                    .inlined_instances
                    .insert(key, schema.clone());
                schema
            }
            Some(name) => {
                self.components
                    .schemas
                    .insert(name.clone(), wire_schema(schema));
                for alias in closed.iter().skip(1) {
                    self.components
                        .schemas
                        .insert(alias.clone(), ref_value(&name));
                }
                self.components.instantiated.insert(key, name.clone());
                ref_value(&name)
            }
            None => {
                if in_place {
                    self.components
                        .inlined_instances
                        .insert(key, schema.clone());
                }
                schema
            }
        }
    }

    /// `reserve_instantiation_name` for a reference back to the instantiation
    /// at `idx`, which makes it recursive.
    fn refer_back(&mut self, idx: usize) -> String {
        let name = self.reserve_instantiation_name(idx);
        self.components.recursive.insert(name.clone());
        name
    }

    /// The component name for the instantiation at `idx`, allocated on first
    /// use: under `inline_generics`, an instance nothing refers back to is
    /// inlined and never named.
    fn reserve_instantiation_name(&mut self, idx: usize) -> String {
        if let Some(name) = &self.instantiating[idx].2 {
            return name.clone();
        }
        let hint = self.instantiating[idx].1.clone();
        let name = self.components.fresh_name("", &hint);
        self.components.allocated.insert(name.clone());
        self.instantiating[idx].2 = Some(name.clone());
        name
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

    /// The mapped-type helper a call's callee names, when it is imported from
    /// a NestJS package — directly, under an alias (`PartialType as
    /// MakePartial`), through a namespace (`swagger.PartialType`) or an in-repo
    /// barrel. A same-named helper of the project's own is not one.
    fn mapped_type_helper(&self, file: &Path, callee: &Expr) -> Option<String> {
        let (package, name) = match callee {
            Expr::Ident(id) => self.project.import_origin(file, id.sym.as_ref())?,
            Expr::Member(m) => {
                let (Expr::Ident(ns), swc_ecma_ast::MemberProp::Ident(prop)) =
                    (m.obj.as_ref(), &m.prop)
                else {
                    return None;
                };
                self.project
                    .namespace_member_origin(file, ns.sym.as_ref(), prop.sym.as_ref())?
            }
            _ => return None,
        };
        let from_nest = matches!(
            package.as_str(),
            "@nestjs/mapped-types" | "@nestjs/swagger" | "@nestjs/graphql"
        );
        let helper = matches!(
            name.as_str(),
            "PartialType" | "OmitType" | "PickType" | "IntersectionType"
        );
        (from_nest && helper).then_some(name)
    }

    /// The keys a `Pick`/`Omit` key type names: string literals, unions of
    /// them, and type aliases of either. `None` for anything else (`keyof`,
    /// a template literal), so the key set is never partial.
    fn string_union_keys(&self, file: &Path, ty: &TsType, depth: usize) -> Option<Vec<String>> {
        const MAX_ALIAS_DEPTH: usize = 8;
        match ty {
            TsType::TsLitType(l) => match &l.lit {
                TsLit::Str(s) => Some(vec![s.value.to_string_lossy().into_owned()]),
                _ => None,
            },
            TsType::TsUnionOrIntersectionType(TsUnionOrIntersectionType::TsUnionType(u)) => {
                let mut keys: Vec<String> = Vec::new();
                for t in &u.types {
                    for key in self.string_union_keys(file, t, depth)? {
                        if !keys.contains(&key) {
                            keys.push(key);
                        }
                    }
                }
                Some(keys)
            }
            TsType::TsParenthesizedType(p) => self.string_union_keys(file, &p.type_ann, depth),
            TsType::TsTypeRef(r) if r.type_params.is_none() && depth < MAX_ALIAS_DEPTH => {
                let TsEntityName::Ident(id) = &r.type_name else {
                    return None;
                };
                // A bound parameter, as lowered where its argument was written.
                if depth == 0
                    && let Some(binding) = self
                        .type_env
                        .as_ref()
                        .and_then(|env| env.get(id.sym.as_ref()))
                {
                    return string_enum_keys(
                        &self.components.schemas,
                        binding.resolved.as_ref()?,
                        0,
                    );
                }
                let (decl_file, Symbol::TypeAlias(alias)) =
                    self.project.resolve(file, id.sym.as_ref())?
                else {
                    return None;
                };
                self.string_union_keys(&decl_file, &alias.type_ann, depth + 1)
            }
            _ => None,
        }
    }

    /// Apply a property-set edit (`Partial`, `Omit`, …) to an object schema
    /// (see `reshape`). An operand that is a component still being lowered (a
    /// recursive `Partial<Node>` inside `Node`) cannot be inlined yet, so the
    /// edit is registered as its own component and applied by
    /// `ComponentSchemas::resolve_deferred`. Any other schema that cannot be
    /// flattened, such as a union, is returned unchanged.
    fn reshape_object(&mut self, schema: Value, edit: &ObjectEdit) -> Value {
        if let Some(edited) = reshape(&self.components.schemas, &schema, edit) {
            return edited;
        }
        let Some(base) = self.components.pending_ref(&schema) else {
            return schema;
        };
        let name = self
            .components
            .fresh_name("", &format!("{}{base}", edit.prefix()));
        self.components.allocated.insert(name.clone());
        self.components
            .deferred
            .push((name.clone(), schema, edit.clone()));
        ref_value(&name)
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

    /// The schema keywords a class-validator decorator (`@MaxLength(100)`,
    /// `@IsInt()`, …) sets, and whether its `{ each: true }` option moves them
    /// onto the elements of an array. `None` for a decorator not imported from
    /// `class-validator`, one without a JSON Schema equivalent, or one whose
    /// arguments cannot be evaluated.
    fn class_validator_constraints(
        &self,
        file: &Path,
        d: &swc_ecma_ast::Decorator,
    ) -> Option<(Vec<Constraint>, bool)> {
        let Expr::Call(call) = &*d.expr else {
            return None;
        };
        let swc_ecma_ast::Callee::Expr(callee) = &call.callee else {
            return None;
        };
        let (package, name) = match &**callee {
            Expr::Ident(id) => self.project.import_origin(file, id.sym.as_ref())?,
            Expr::Member(m) => {
                let (Expr::Ident(ns), swc_ecma_ast::MemberProp::Ident(prop)) =
                    (m.obj.as_ref(), &m.prop)
                else {
                    return None;
                };
                self.project
                    .namespace_member_origin(file, ns.sym.as_ref(), prop.sym.as_ref())?
            }
            _ => return None,
        };
        if package != "class-validator" {
            return None;
        }
        let args: Vec<&Expr> = call
            .args
            .iter()
            .map(|a| a.spread.is_none().then_some(&*a.expr))
            .collect::<Option<_>>()?;
        let number = |i: usize| match crate::constval::value(self.project, file, args.get(i)?)? {
            EnumValue::Num(n) if n.is_finite() => Some(n),
            _ => None,
        };
        // A length or a count: a non-negative integer.
        let count = |i: usize| {
            number(i)
                .filter(|n| *n >= 0.0 && n.fract() == 0.0)
                .map(number_json)
        };
        let bound = |i: usize| number(i).map(number_json);
        let constraints = match name.as_str() {
            "IsInt" => vec![Constraint::new(NUMERIC, "type", json!("integer"))],
            "Min" => vec![Constraint::new(NUMERIC, "minimum", bound(0)?)],
            "Max" => vec![Constraint::new(NUMERIC, "maximum", bound(0)?)],
            "IsPositive" => vec![Constraint::new(NUMERIC, "exclusiveMinimum", json!(0))],
            "IsNegative" => vec![Constraint::new(NUMERIC, "exclusiveMaximum", json!(0))],
            "MinLength" => vec![Constraint::new(STRING, "minLength", count(0)?)],
            "MaxLength" => vec![Constraint::new(STRING, "maxLength", count(0)?)],
            "Length" => {
                let mut out = vec![Constraint::new(STRING, "minLength", count(0)?)];
                // `Length(min, max?)`: the second argument may be the options.
                if let Some(max) = count(1) {
                    out.push(Constraint::new(STRING, "maxLength", max));
                }
                out
            }
            "ArrayMinSize" => vec![Constraint::new(ARRAY, "minItems", count(0)?)],
            "ArrayMaxSize" => vec![Constraint::new(ARRAY, "maxItems", count(0)?)],
            "ArrayNotEmpty" => vec![Constraint::new(ARRAY, "minItems", json!(1))],
            "IsEmail" => vec![Constraint::new(STRING, "format", json!("email"))],
            "IsUrl" => vec![Constraint::new(STRING, "format", json!("uri"))],
            "IsUUID" => vec![Constraint::new(STRING, "format", json!("uuid"))],
            "IsDateString" => vec![Constraint::new(STRING, "format", json!("date-time"))],
            "Matches" => vec![Constraint::new(
                STRING,
                "pattern",
                Value::String(self.matches_pattern(file, &args)?),
            )],
            _ => return None,
        };
        let each = args.last().is_some_and(|last| {
            let mut holder = None;
            crate::globalprefix::options_object(self.project, file, last, &mut holder).is_some_and(
                |(decl_file, o)| {
                    crate::constval::object_value(o, "each")
                        .and_then(|v| crate::constval::boolean(self.project, &decl_file, &v))
                        == Some(true)
                },
            )
        });
        Some((constraints, each))
    }

    /// The JSON Schema `pattern` of `@Matches(/re/)` or `@Matches('re', 'flags')`.
    /// A flag that changes what the expression matches (`i`, `m`, `s`) has no
    /// `pattern` spelling, so such a pattern is not lowered.
    fn matches_pattern(&self, file: &Path, args: &[&Expr]) -> Option<String> {
        let (source, flags) = match crate::constval::unwrap(args.first()?) {
            Expr::Lit(Lit::Regex(r)) => (r.exp.to_string(), r.flags.to_string()),
            first => {
                let source = crate::constval::string(self.project, file, first)?;
                let flags = args
                    .get(1)
                    .and_then(|e| crate::constval::string(self.project, file, e))
                    .unwrap_or_default();
                (source, flags)
            }
        };
        flags
            .chars()
            .all(|f| matches!(f, 'g' | 'u' | 'd' | 'y'))
            .then_some(source)
    }

    /// Whether a property's declared type admits `undefined`, directly or
    /// through type aliases, which makes it optional on the wire like a `?`.
    pub(crate) fn admits_undefined(&self, file: &Path, ty: &TsType, depth: usize) -> bool {
        self.admits_undefined_in(self.type_env.as_ref(), file, ty, depth)
    }

    /// `admits_undefined` with the type parameters of `env` in scope.
    fn admits_undefined_in(
        &self,
        env: Option<&TypeEnv>,
        file: &Path,
        ty: &TsType,
        depth: usize,
    ) -> bool {
        const MAX_ALIAS_DEPTH: usize = 8;
        match ty {
            TsType::TsKeywordType(k) => matches!(
                k.kind,
                TsKeywordTypeKind::TsUndefinedKeyword | TsKeywordTypeKind::TsVoidKeyword
            ),
            TsType::TsParenthesizedType(p) => {
                self.admits_undefined_in(env, file, &p.type_ann, depth)
            }
            TsType::TsUnionOrIntersectionType(TsUnionOrIntersectionType::TsUnionType(u)) => u
                .types
                .iter()
                .any(|t| self.admits_undefined_in(env, file, t, depth)),
            // `unknown`/`any` leave the other constituents' values as they are.
            TsType::TsUnionOrIntersectionType(TsUnionOrIntersectionType::TsIntersectionType(i)) => {
                let constraining: Vec<&TsType> = i
                    .types
                    .iter()
                    .map(|t| &**t)
                    .filter(|t| {
                        !matches!(t, TsType::TsKeywordType(k) if matches!(
                            k.kind,
                            TsKeywordTypeKind::TsUnknownKeyword | TsKeywordTypeKind::TsAnyKeyword
                        ))
                    })
                    .collect();
                !constraining.is_empty()
                    && constraining
                        .iter()
                        .all(|t| self.admits_undefined_in(env, file, t, depth))
            }
            TsType::TsTypeRef(r) if depth < MAX_ALIAS_DEPTH => {
                // A bound type parameter, checked where its type was written
                // (see `type_ref_schema`).
                if let TsEntityName::Ident(id) = &r.type_name
                    && r.type_params.is_none()
                    && let Some(binding) = env.and_then(|env| env.get(id.sym.as_ref()))
                {
                    return binding.admits_undefined.unwrap_or_else(|| {
                        self.admits_undefined_in(
                            binding.scope.as_deref(),
                            &binding.origin_file,
                            &binding.ty,
                            depth + 1,
                        )
                    });
                }
                if let TsEntityName::Ident(id) = &r.type_name
                    && self.passthrough_types.iter().any(|t| id.sym == *t)
                    && let Some(first) = r.type_params.as_ref().and_then(|a| a.params.first())
                {
                    return self.admits_undefined_in(env, file, first, depth + 1);
                }
                // Transparent wrappers. A bare `Promise` property is a promise,
                // never `undefined`; only `Awaited` looks through one.
                if let TsEntityName::Ident(id) = &r.type_name
                    && matches!(id.sym.as_ref(), "Awaited" | "Readonly")
                    && (id.sym != "Awaited" || self.project.resolve(file, "Awaited").is_none())
                    && let Some(first) = r.type_params.as_ref().and_then(|a| a.params.first())
                {
                    return if id.sym == "Awaited" {
                        self.awaited_admits_undefined(env, file, first, depth + 1)
                    } else {
                        self.admits_undefined_in(env, file, first, depth + 1)
                    };
                }
                let resolved = match &r.type_name {
                    TsEntityName::Ident(id) => self.project.resolve(file, id.sym.as_ref()),
                    TsEntityName::TsQualifiedName(q) => self.project.resolve_namespace_member(
                        file,
                        &entity_name(&q.left),
                        q.right.sym.as_ref(),
                    ),
                };
                match resolved {
                    Some((decl_file, Symbol::TypeAlias(alias))) => {
                        let scope =
                            self.alias_env(env, file, &decl_file, &alias, r.type_params.as_deref());
                        self.admits_undefined_in(
                            scope.as_ref(),
                            &decl_file,
                            &alias.type_ann,
                            depth + 1,
                        )
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// The schema of `ty` where the document needs one: a property, an
    /// element, a map value or a conjunct.
    fn nested_schema(&mut self, file: &Path, ty: &TsType) -> Value {
        wire_schema(self.ts_type_to_schema(file, ty))
    }

    /// The bindings an alias body is checked under: its own parameters bound
    /// to the arguments of a reference to it, written in `file` under `env`,
    /// or to their defaults. Never the referencing scope's bindings, which may
    /// share names the body uses; `None` for a non-generic alias.
    fn alias_env(
        &self,
        env: Option<&TypeEnv>,
        file: &Path,
        decl_file: &Path,
        alias: &swc_ecma_ast::TsTypeAliasDecl,
        args: Option<&TsTypeParamInstantiation>,
    ) -> Option<TypeEnv> {
        let params = alias.type_params.as_ref()?;
        let mut scope = TypeEnv::new();
        for (i, param) in params.params.iter().enumerate() {
            // Decided only if the body reaches the parameter: eagerly, a chain
            // of aliases defaulting to one another is checked exponentially.
            let (origin, ty, outer) = match (args.and_then(|a| a.params.get(i)), &param.default) {
                (Some(arg), _) => (file, arg, env.cloned()),
                (None, Some(default)) => (decl_file, default, Some(scope.clone())),
                (None, None) => continue,
            };
            scope.insert(
                param.name.sym.to_string(),
                TypeBinding {
                    origin_file: origin.to_path_buf(),
                    ty: (**ty).clone(),
                    resolved: None,
                    admits_undefined: None,
                    awaited_admits_undefined: None,
                    scope: outer.map(std::rc::Rc::new),
                },
            );
        }
        Some(scope)
    }

    /// `admits_undefined` for `Awaited<T>`: a `Promise` in `T`, written
    /// directly, in a union or through an alias, is unwrapped first.
    fn awaited_admits_undefined(
        &self,
        env: Option<&TypeEnv>,
        file: &Path,
        ty: &TsType,
        depth: usize,
    ) -> bool {
        const MAX_ALIAS_DEPTH: usize = 8;
        if depth >= MAX_ALIAS_DEPTH {
            return false;
        }
        match ty {
            TsType::TsParenthesizedType(p) => {
                self.awaited_admits_undefined(env, file, &p.type_ann, depth)
            }
            TsType::TsUnionOrIntersectionType(TsUnionOrIntersectionType::TsUnionType(u)) => u
                .types
                .iter()
                .any(|t| self.awaited_admits_undefined(env, file, t, depth)),
            TsType::TsTypeRef(r) => {
                // A bound parameter is awaited where its type was written.
                if let TsEntityName::Ident(id) = &r.type_name
                    && r.type_params.is_none()
                    && let Some(binding) = env.and_then(|env| env.get(id.sym.as_ref()))
                {
                    return binding.awaited_admits_undefined.unwrap_or_else(|| {
                        self.awaited_admits_undefined(
                            binding.scope.as_deref(),
                            &binding.origin_file,
                            &binding.ty,
                            depth + 1,
                        )
                    });
                }
                if let TsEntityName::Ident(id) = &r.type_name
                    && id.sym == "Promise"
                {
                    return r
                        .type_params
                        .as_ref()
                        .and_then(|a| a.params.first())
                        .is_some_and(|arg| {
                            self.awaited_admits_undefined(env, file, arg, depth + 1)
                        });
                }
                let resolved = match &r.type_name {
                    TsEntityName::Ident(id) => self.project.resolve(file, id.sym.as_ref()),
                    TsEntityName::TsQualifiedName(q) => self.project.resolve_namespace_member(
                        file,
                        &entity_name(&q.left),
                        q.right.sym.as_ref(),
                    ),
                };
                match resolved {
                    Some((decl_file, Symbol::TypeAlias(alias))) => {
                        let scope =
                            self.alias_env(env, file, &decl_file, &alias, r.type_params.as_deref());
                        self.awaited_admits_undefined(
                            scope.as_ref(),
                            &decl_file,
                            &alias.type_ann,
                            depth + 1,
                        )
                    }
                    _ => self.admits_undefined_in(env, file, ty, depth),
                }
            }
            _ => self.admits_undefined_in(env, file, ty, depth),
        }
    }

    /// Whether an unannotated field's initialiser asserts a type admitting
    /// `undefined` (`x = undefined as string | undefined`).
    fn asserted_undefined(&self, file: &Path, init: &Expr) -> bool {
        match init {
            Expr::TsAs(a) => self.admits_undefined(file, &a.type_ann, 0),
            Expr::Paren(p) => self.asserted_undefined(file, &p.expr),
            _ => false,
        }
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

/// `never`: a schema no value satisfies.
fn never_schema() -> Value {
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

/// A numeric property key as JavaScript spells it once it becomes a string
/// (`0x10` -> `16`, `1e21` -> `1e+21`): ECMAScript's `Number::toString`, built
/// on the shortest round-tripping digits, which Rust's `{:e}` also produces.
fn js_number_key(n: f64) -> String {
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
fn property_key(key: &Expr) -> Option<String> {
    match key {
        Expr::Ident(i) => Some(i.sym.to_string()),
        Expr::Lit(Lit::Str(s)) => Some(s.value.to_string_lossy().into_owned()),
        Expr::Lit(Lit::Num(n)) => Some(js_number_key(n.value)),
        _ => None,
    }
}

/// The name of a class member, `None` for a computed or private (`#x`) key.
fn prop_name_key(key: &swc_ecma_ast::PropName) -> Option<String> {
    match key {
        swc_ecma_ast::PropName::Ident(i) => Some(i.sym.to_string()),
        swc_ecma_ast::PropName::Str(s) => Some(s.value.to_string_lossy().into_owned()),
        swc_ecma_ast::PropName::Num(n) => Some(js_number_key(n.value)),
        _ => None,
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

const NUMERIC: &[&str] = &["number", "integer"];
const STRING: &[&str] = &["string"];
const ARRAY: &[&str] = &["array"];

/// A schema keyword a validation decorator sets, on a schema whose `type` is
/// one of `types`: `@MaxLength(5)` says nothing about a number.
struct Constraint {
    types: &'static [&'static str],
    keyword: &'static str,
    value: Value,
}

impl Constraint {
    fn new(types: &'static [&'static str], keyword: &'static str, value: Value) -> Self {
        Self {
            types,
            keyword,
            value,
        }
    }
}

/// Set `c` on `schema`, on each branch of a union (`T | null`) when it is
/// one, and on the elements of an array when `each` is set. A `$ref` is left
/// alone: the component it names is shared by every other use.
fn constrain(schema: &mut Value, c: &Constraint, each: bool) {
    let Value::Object(m) = schema else {
        return;
    };
    for key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(branches)) = m.get_mut(key) {
            for branch in branches {
                constrain(branch, c, each);
            }
        }
    }
    let types: Vec<&str> = match m.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
        _ => return,
    };
    if each && types.contains(&"array") {
        if let Some(items) = m.get_mut("items") {
            constrain(items, c, false);
        }
        return;
    }
    if !types.iter().any(|t| c.types.contains(t)) {
        return;
    }
    match c.keyword {
        // `IsInt` narrows `number` to `integer`, keeping any other type.
        "type" => match m.get_mut("type") {
            Some(Value::Array(ts)) => ts
                .iter_mut()
                .filter(|t| *t == "number")
                .for_each(|t| *t = c.value.clone()),
            Some(t) => *t = c.value.clone(),
            None => {}
        },
        // The type's own format (`date-time` for a `Date`) stays.
        "format" if m.contains_key("format") => {}
        keyword => {
            m.insert(keyword.into(), c.value.clone());
        }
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

fn enum_value_type(v: &EnumValue) -> &'static str {
    match v {
        EnumValue::Str(_) => "string",
        EnumValue::Num(_) => "number",
    }
}

/// An enum value as JSON, a whole number written as an integer (`1`, not `1.0`).
fn enum_value_json(v: &EnumValue) -> Value {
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

fn entity_name(e: &TsEntityName) -> String {
    match e {
        TsEntityName::Ident(i) => i.sym.to_string(),
        TsEntityName::TsQualifiedName(q) => {
            format!("{}.{}", entity_name(&q.left), q.right.sym)
        }
    }
}

/// The keys a lowered string-literal union admits: `enum` values of a
/// `string` schema, or of every `anyOf` branch, through component `$ref`s.
fn string_enum_keys(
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

/// A declaration's own generic type parameters, in order, with their
/// defaults (`[("T", None)]` for `interface Foo<T>`). Empty for a non-generic
/// declaration.
/// Merged interface declarations share their parameters, and any of them may
/// add defaults or defaulted parameters.
fn generic_params(sym: &Symbol) -> Vec<(String, Option<Box<TsType>>)> {
    let decls: Vec<&swc_ecma_ast::TsTypeParamDecl> = match sym {
        Symbol::Interface(i) => i.decls().filter_map(|d| d.type_params.as_deref()).collect(),
        Symbol::TypeAlias(a) => a.type_params.as_deref().into_iter().collect(),
        Symbol::Class(c) => c.type_params.as_deref().into_iter().collect(),
        Symbol::Enum(_) => Vec::new(),
    };
    // A later declaration may add parameters, as long as they have defaults.
    let Some(longest) = decls.iter().max_by_key(|d| d.params.len()) else {
        return Vec::new();
    };
    longest
        .params
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let default = decls.iter().find_map(|d| d.params.get(i)?.default.clone());
            (p.name.sym.to_string(), default)
        })
        .collect()
}

fn keyword_schema(k: TsKeywordTypeKind) -> Value {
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
fn filter_union(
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

/// A property-set edit, as made by `Partial`/`Required`/`Omit`/`Pick` and
/// their `@nestjs/mapped-types` counterparts.
#[derive(Clone)]
enum ObjectEdit {
    AllOptional,
    AllRequired,
    Omit(Vec<String>),
    Pick(Vec<String>),
    /// Make these properties optional.
    Relax(Vec<String>),
}

impl ObjectEdit {
    /// Prefix of the component name a deferred edit is registered under.
    fn prefix(&self) -> &'static str {
        match self {
            Self::AllOptional => "Partial",
            Self::AllRequired => "Required",
            Self::Omit(_) => "Omit",
            Self::Pick(_) => "Pick",
            Self::Relax(_) => "Optional",
        }
    }
}

/// The object `schema` flattens to, or, past an unresolved ancestor, the one
/// the branches beside it flatten to.
fn inherited_object(
    schemas: &IndexMap<String, Value>,
    schema: &Value,
) -> Option<Map<String, Value>> {
    if let Some(obj) = flatten_object(schemas, schema, 0) {
        return Some(obj);
    }
    let mut split = Split::default();
    split_unresolved(schemas, schema, &mut split, 0)?;
    flatten_object(schemas, &json!({ "allOf": split.resolvable }), 0)
}

/// Apply a property-set edit to `schema`, inlined into one object first so
/// inherited properties are edited too. A parent nestoa could not resolve
/// (`x-unresolved`) cannot be inlined: it is kept as an `allOf` branch beside
/// the edited remainder, so the gap stays visible. `None` when `schema` is not
/// object-shaped.
fn reshape(schemas: &IndexMap<String, Value>, schema: &Value, edit: &ObjectEdit) -> Option<Value> {
    if let Some(obj) = flatten_object(schemas, schema, 0) {
        return Some(apply_edit(obj, edit));
    }
    let mut split = Split::default();
    split_unresolved(schemas, schema, &mut split, 0)?;
    if split.unresolved.is_empty() || split.resolvable.is_empty() {
        return None;
    }
    let obj = flatten_object(schemas, &json!({ "allOf": split.resolvable }), 0)?;
    split.unresolved.push(apply_edit(obj, edit));
    let mut out = split.annotations;
    out.insert("allOf".into(), Value::Array(split.unresolved));
    Some(Value::Object(out))
}

/// An object schema split by `split_unresolved`.
#[derive(Default)]
struct Split {
    unresolved: Vec<Value>,
    resolvable: Vec<Value>,
    /// Annotations (`description`, …) of the `allOf` wrappers walked through,
    /// the outermost kept on a clash.
    annotations: Map<String, Value>,
}

/// Split an object schema into its `x-unresolved` parents and the branches
/// that flatten, following `$ref`s and `allOf`s. `None` if any other part
/// cannot be flattened.
fn split_unresolved(
    schemas: &IndexMap<String, Value>,
    schema: &Value,
    split: &mut Split,
    depth: usize,
) -> Option<()> {
    const MAX_DEPTH: usize = 32;
    if depth > MAX_DEPTH {
        return None;
    }
    if flatten_object(schemas, schema, depth).is_some() {
        split.resolvable.push(schema.clone());
        return Some(());
    }
    let map = schema.as_object()?;
    if map.contains_key("x-unresolved") {
        split.unresolved.push(schema.clone());
        return Some(());
    }
    if let Some(target) = map.get("$ref").and_then(Value::as_str) {
        let target = schemas.get(target.strip_prefix("#/components/schemas/")?)?;
        return split_unresolved(schemas, target, split, depth + 1);
    }
    let branches = map.get("allOf")?.as_array()?;
    for (k, v) in map {
        if k == "allOf" {
            continue;
        }
        if !is_annotation(k) {
            return None;
        }
        split
            .annotations
            .entry(k.clone())
            .or_insert_with(|| v.clone());
    }
    for branch in branches {
        split_unresolved(schemas, branch, split, depth + 1)?;
    }
    Some(())
}

/// Edit the property set of a flattened object schema.
fn apply_edit(mut obj: Map<String, Value>, edit: &ObjectEdit) -> Value {
    let keys: Vec<String> = match obj.get("properties") {
        Some(Value::Object(props)) => props.keys().cloned().collect(),
        _ => Vec::new(),
    };
    let mut required: Vec<String> = match obj.remove("required") {
        Some(Value::Array(r)) => r
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
    match edit {
        ObjectEdit::AllOptional => required.clear(),
        ObjectEdit::Relax(keys) => required.retain(|k| !keys.contains(k)),
        ObjectEdit::AllRequired => required = keys,
        ObjectEdit::Omit(drop) | ObjectEdit::Pick(drop) => {
            let keep = |k: &str| drop.iter().any(|d| d == k) == matches!(edit, ObjectEdit::Pick(_));
            if let Some(Value::Object(props)) = obj.get_mut("properties") {
                props.retain(|k, _| keep(k));
            }
            required.retain(|k| keep(k));
        }
    }
    if !required.is_empty() {
        obj.insert(
            "required".into(),
            Value::Array(required.into_iter().map(Value::String).collect()),
        );
    }
    Value::Object(obj)
}

/// Inline `schema` into a single object: a `$ref` is replaced by its
/// component and `allOf` branches are merged as an intersection: their
/// `properties` and `required` are combined, a property several branches
/// declare keeps every schema, and other keywords go through `merge_keyword`.
/// `None` for anything that is not object-shaped, or whose branches carry
/// constraints one object cannot combine (including any dictionary keyword).
fn flatten_object(
    schemas: &IndexMap<String, Value>,
    schema: &Value,
    depth: usize,
) -> Option<Map<String, Value>> {
    const MAX_DEPTH: usize = 32;
    let Value::Object(map) = schema else {
        return None;
    };
    if depth > MAX_DEPTH {
        return None;
    }
    let siblings = |skip: &str| -> Map<String, Value> {
        let mut m = map.clone();
        m.remove(skip);
        m
    };
    if let Some(target) = map.get("$ref").and_then(Value::as_str) {
        let name = target.strip_prefix("#/components/schemas/")?;
        let mut out = flatten_object(schemas, schemas.get(name)?, depth + 1)?;
        out.extend(siblings("$ref"));
        return Some(out);
    }
    if let Some(Value::Array(branches)) = map.get("allOf") {
        let mut out = Map::new();
        let mut props = Map::new();
        let mut required: Vec<Value> = Vec::new();
        for branch in branches {
            let mut b = flatten_object(schemas, branch, depth + 1)?;
            // A dictionary keyword only governs the properties its own branch
            // does not declare; beside merged `properties` it would stop
            // applying to the other branches' fields, so such a shape stays
            // unflattened.
            if branches.len() > 1 && DICTIONARY_KEYWORDS.iter().any(|k| b.contains_key(*k)) {
                return None;
            }
            if let Some(Value::Object(p)) = b.remove("properties") {
                intersect_schema_map(&mut props, p);
            }
            if let Some(Value::Array(r)) = b.remove("required") {
                for k in r {
                    if !required.contains(&k) {
                        required.push(k);
                    }
                }
            }
            for (k, v) in b {
                merge_keyword(&mut out, k, v)?;
            }
        }
        out.extend(siblings("allOf"));
        out.insert("type".into(), Value::String("object".into()));
        out.insert("properties".into(), Value::Object(props));
        if !required.is_empty() {
            out.insert("required".into(), Value::Array(required));
        }
        return Some(out);
    }
    let is_object =
        map.get("type").and_then(Value::as_str) == Some("object") || map.contains_key("properties");
    is_object.then(|| map.clone())
}

/// Merge `incoming` into a `properties` map as an intersection: a name both
/// declare keeps both schemas, combined with `allOf`.
fn intersect_schema_map(into: &mut Map<String, Value>, incoming: Map<String, Value>) {
    for (k, v) in incoming {
        match into.get_mut(&k) {
            Some(existing) if *existing != v => {
                *existing = json!({ "allOf": [existing.take(), v] });
            }
            Some(_) => {}
            None => {
                into.insert(k, v);
            }
        }
    }
}

/// Keywords constraining the properties a schema does not declare by name.
const DICTIONARY_KEYWORDS: [&str; 4] = [
    "additionalProperties",
    "patternProperties",
    "propertyNames",
    "unevaluatedProperties",
];

/// Merge one keyword of an `allOf` branch into the flattened object.
/// Annotations keep the later value; `None` means two constraints differ in a
/// way a single object cannot express.
fn merge_keyword(out: &mut Map<String, Value>, key: String, value: Value) -> Option<()> {
    match out.get_mut(&key) {
        None => {
            out.insert(key, value);
        }
        Some(existing) if *existing == value => {}
        Some(existing) if is_annotation(&key) => *existing = value,
        Some(_) => return None,
    }
    Some(())
}

/// Keywords that document a schema without constraining its instances.
fn is_annotation(key: &str) -> bool {
    matches!(
        key,
        "title" | "description" | "example" | "examples" | "default" | "deprecated"
    ) || key.starts_with("x-")
}

/// The string literals of an array expression such as the key list of
/// `OmitType(Dto, ['a', 'b'] as const)`. `None` if any entry is not a string
/// literal (a constant, a spread), so the key set is never partial.
fn string_array_keys(expr: &Expr) -> Option<Vec<String>> {
    match expr {
        Expr::TsConstAssertion(c) => string_array_keys(&c.expr),
        Expr::TsAs(a) => string_array_keys(&a.expr),
        Expr::Paren(p) => string_array_keys(&p.expr),
        Expr::Array(arr) => arr
            .elems
            .iter()
            .map(|el| match el {
                Some(el) if el.spread.is_none() => match el.expr.as_ref() {
                    Expr::Lit(Lit::Str(s)) => Some(s.value.to_string_lossy().into_owned()),
                    _ => None,
                },
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// A class reference (`Dto`, `Models.Dto`) as a type-entity name.
fn entity_name_of(expr: &Expr) -> Option<TsEntityName> {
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
fn heritage_label(expr: &Expr) -> String {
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
fn ref_value(name: &str) -> Value {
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

/// `NonNullable<T>`: `schema` without its `null` member. A `$ref` to a
/// nullable component is inlined, since the component itself must stay as is.
fn strip_null(schemas: &IndexMap<String, Value>, schema: Value) -> Value {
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
fn make_nullable(schema: Value) -> Value {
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

fn attach_doc(schema: &mut Value, doc: &JsDoc) {
    if let Value::Object(m) = schema {
        attach_doc_to_map(m, doc);
    }
}

fn attach_doc_to_map(m: &mut Map<String, Value>, doc: &JsDoc) {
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

#[cfg(test)]
mod tests;
