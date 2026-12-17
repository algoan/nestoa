//! `keyof typeof X`, where `X` is an enum or a constant object literal.

use std::path::Path;

use indexmap::IndexSet;
use serde_json::{Value, json};
use swc_ecma_ast::{Expr, Prop, PropName, PropOrSpread, TsEntityName, TsType, TsTypeQueryExpr};

use crate::constval::dotted_name;
use crate::symbols::{Project, Symbol, enum_member_values};

use super::SchemaCtx;

/// How many constants a key set may go through, which also stops a constant
/// spread into itself.
const MAX_DEPTH: usize = 16;

impl SchemaCtx<'_> {
    /// `keyof typeof X`: the member names of an enum `X`, or the keys of a
    /// constant `X` initialised with an object literal. Any other `keyof` is
    /// `None`: an object's `properties` leave out its index signatures, so its
    /// key set cannot be read off its schema.
    pub(super) fn keyof_schema(&self, file: &Path, operand: &TsType) -> Option<Value> {
        let TsType::TsTypeQuery(q) = operand else {
            return None;
        };
        let TsTypeQueryExpr::TsEntityName(TsEntityName::Ident(id)) = &q.expr_name else {
            return None;
        };
        let names = value_keys(self.project, file, id.sym.as_ref(), 0)?;
        Some(if names.is_empty() {
            json!({ "not": {} })
        } else {
            json!({ "type": "string", "enum": names.into_iter().collect::<Vec<_>>() })
        })
    }
}

/// The keys of the value `name` names in `file`: an enum's member names, or
/// the keys of a constant object.
fn value_keys(
    project: &Project,
    file: &Path,
    name: &str,
    depth: usize,
) -> Option<IndexSet<String>> {
    if let Some((_, Symbol::Enum(e))) = project.resolve(file, name) {
        return Some(enum_member_values(&e).into_iter().map(|(n, _)| n).collect());
    }
    if depth > MAX_DEPTH {
        return None;
    }
    let (decl_file, c) = project.resolve_const(file, name)?;
    // An annotation replaces the literal's keys, `Record<string, T>` with `string`.
    if c.is_annotated() {
        return None;
    }
    object_keys(project, &decl_file, c.init(), depth + 1)
}

/// The keys of the object `expr` evaluates to, in source order. `None` when
/// one of them can't be read: a computed or numeric key, or a spread of
/// anything but an enum or another such object.
fn object_keys(
    project: &Project,
    file: &Path,
    expr: &Expr,
    depth: usize,
) -> Option<IndexSet<String>> {
    let o = match without_wrappers(expr) {
        Expr::Object(o) => o,
        Expr::Ident(i) => return value_keys(project, file, &i.sym, depth),
        _ => return None,
    };
    let mut keys = IndexSet::new();
    for prop in &o.props {
        match prop {
            PropOrSpread::Spread(s) => {
                let name = dotted_name(without_wrappers(&s.expr))?;
                keys.extend(value_keys(project, file, &name, depth)?);
            }
            PropOrSpread::Prop(p) => {
                let key = match p.as_ref() {
                    Prop::Shorthand(i) => Some(i.sym.to_string()),
                    Prop::KeyValue(kv) => prop_name(&kv.key),
                    Prop::Method(m) => prop_name(&m.key),
                    Prop::Getter(g) => prop_name(&g.key),
                    Prop::Setter(s) => prop_name(&s.key),
                    Prop::Assign(_) => None,
                };
                keys.insert(key?);
            }
        }
    }
    Some(keys)
}

fn prop_name(key: &PropName) -> Option<String> {
    match key {
        PropName::Ident(i) => Some(i.sym.to_string()),
        PropName::Str(s) => Some(s.value.to_string_lossy().into_owned()),
        _ => None,
    }
}

/// `expr` without the wrappers that keep its literal type: parentheses,
/// `as const` and `satisfies T`. `as T` is kept, since it replaces that type.
fn without_wrappers(expr: &Expr) -> &Expr {
    match expr {
        Expr::Paren(p) => without_wrappers(&p.expr),
        Expr::TsConstAssertion(c) => without_wrappers(&c.expr),
        Expr::TsSatisfies(s) => without_wrappers(&s.expr),
        _ => expr,
    }
}
