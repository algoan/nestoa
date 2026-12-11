//! Property-set edits (`Partial`, `Pick`, `Omit`, …) and object flattening.

use std::path::Path;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use swc_ecma_ast::{Expr, Lit, TsEntityName, TsLit, TsType, TsUnionOrIntersectionType};

use crate::symbols::Symbol;

use super::SchemaCtx;
use super::names::{ref_value, string_enum_keys};

impl<'a> SchemaCtx<'a> {
    /// The mapped-type helper a call's callee names, when it is imported from
    /// a NestJS package — directly, under an alias (`PartialType as
    /// MakePartial`), through a namespace (`swagger.PartialType`) or an in-repo
    /// barrel. A same-named helper of the project's own is not one.
    pub(super) fn mapped_type_helper(&self, file: &Path, callee: &Expr) -> Option<String> {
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
    pub(super) fn string_union_keys(
        &self,
        file: &Path,
        ty: &TsType,
        depth: usize,
    ) -> Option<Vec<String>> {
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
    pub(super) fn reshape_object(&mut self, schema: Value, edit: &ObjectEdit) -> Value {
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
}

/// A property-set edit, as made by `Partial`/`Required`/`Omit`/`Pick` and
/// their `@nestjs/mapped-types` counterparts.
#[derive(Clone)]
pub(super) enum ObjectEdit {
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
pub(super) fn inherited_object(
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
pub(super) fn reshape(
    schemas: &IndexMap<String, Value>,
    schema: &Value,
    edit: &ObjectEdit,
) -> Option<Value> {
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
pub(super) fn flatten_object(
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
pub(super) fn merge_keyword(out: &mut Map<String, Value>, key: String, value: Value) -> Option<()> {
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
pub(super) fn string_array_keys(expr: &Expr) -> Option<Vec<String>> {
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
