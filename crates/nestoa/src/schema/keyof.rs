//! `keyof typeof X`, where `X` is an enum or a constant object literal.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use indexmap::IndexSet;
use serde_json::json;
use swc_common::{BytePos, Spanned};
use swc_ecma_ast::{
    Expr, MemberProp, Prop, PropName, PropOrSpread, TsEntityName, TsEnumDecl, TsType,
    TsTypeQueryExpr,
};

use crate::symbols::{ConstInit, Project, Shared, Symbol, enum_member_values};

use super::SchemaCtx;

impl SchemaCtx<'_> {
    /// `keyof typeof X`: the member names of an enum `X`, or the keys of a
    /// constant `X` initialised with an object literal. Any other `keyof` is
    /// `None`: an object's `properties` leave out its index signatures, so its
    /// key set cannot be read off its schema.
    pub(super) fn keyof_schema(&self, file: &Path, operand: &TsType) -> Option<serde_json::Value> {
        let TsType::TsTypeQuery(q) = operand else {
            return None;
        };
        let TsTypeQueryExpr::TsEntityName(TsEntityName::Ident(id)) = &q.expr_name else {
            return None;
        };
        let mut reader = KeyReader {
            project: self.project,
            constants: HashMap::new(),
        };
        let names = reader.value_keys(file, id.sym.as_ref())?;
        Some(if names.is_empty() {
            json!({ "not": {} })
        } else {
            json!({ "type": "string", "enum": names.into_iter().collect::<Vec<_>>() })
        })
    }
}

type Keys = IndexSet<String>;

/// A value whose keys `keyof typeof` reads.
enum Value {
    Enum(Shared<TsEnumDecl>),
    Const(ConstInit),
    /// Another value declaration, such as a function, which shadows any
    /// further one of its name but has no keys nestoa reads.
    Other,
}

struct KeyReader<'a> {
    project: &'a Project,
    /// The keys of each constant read so far, by its initializer, so a
    /// constant spread many times is read once. `None` while it is being read,
    /// which stops a constant spread into itself.
    constants: HashMap<(PathBuf, BytePos), Option<Keys>>,
}

impl KeyReader<'_> {
    /// The keys of the value `name` names in `file`: an enum's member names,
    /// or the keys of a constant object.
    fn value_keys(&mut self, file: &Path, name: &str) -> Option<Keys> {
        let (decl_file, c) = match self.resolve(file, name)? {
            (decl_file, Value::Enum(e)) => {
                // A namespace merged into the enum adds its exports as keys.
                let merged = self
                    .project
                    .symbols
                    .get(&decl_file)?
                    .namespaces
                    .contains_key(&*e.id.sym);
                return (!merged)
                    .then(|| enum_member_values(&e).into_iter().map(|(n, _)| n).collect());
            }
            (decl_file, Value::Const(c)) => (decl_file, c),
            (_, Value::Other) => return None,
        };
        // An annotation replaces the literal's keys, `Record<string, T>` with `string`.
        if c.is_annotated() {
            return None;
        }
        let id = (decl_file.clone(), c.init().span_lo());
        if let Some(seen) = self.constants.get(&id) {
            return seen.clone();
        }
        self.constants.insert(id.clone(), None);
        // A name inside a namespace may be one of its own declarations,
        // which a lookup from the file would miss.
        let scope = (!c.in_namespace()).then_some(decl_file.as_path());
        let keys = self.object_keys(scope, c.init());
        self.constants.insert(id, keys.clone());
        keys
    }

    /// The enum or constant `name` names in `file`. A plain name is the first
    /// one visible, so a local constant shadows an enum `export *` brings in.
    fn resolve(&self, file: &Path, name: &str) -> Option<(PathBuf, Value)> {
        if name.contains('.') {
            return match self.project.resolve(file, name) {
                Some((decl_file, Symbol::Enum(e))) => Some((decl_file, Value::Enum(e))),
                _ => {
                    let (decl_file, c) = self.project.resolve_const(file, name)?;
                    Some((decl_file, Value::Const(c)))
                }
            };
        }
        self.project.resolve_value(file, name, &|fs, n| {
            if let Some(c) = fs.consts.get(n) {
                return Some(Value::Const(c.clone()));
            }
            match fs.declared.get(n) {
                Some(Symbol::Enum(e)) => Some(Value::Enum(e.clone())),
                Some(Symbol::Class(_)) => Some(Value::Other),
                _ if fs.functions.contains_key(n) || fs.namespaces.contains_key(n) => {
                    Some(Value::Other)
                }
                _ => None,
            }
        })
    }

    /// The keys of the object `expr` evaluates to, in source order. `None`
    /// when one of them can't be read: a computed or numeric key, a spread of
    /// anything but an enum or another such object, or a name `scope` can't
    /// look up.
    fn object_keys(&mut self, scope: Option<&Path>, expr: &Expr) -> Option<Keys> {
        let o = match without_wrappers(expr) {
            Expr::Object(o) => o,
            Expr::Ident(i) => return self.value_keys(scope?, &i.sym),
            _ => return None,
        };
        let mut keys = Keys::new();
        for prop in &o.props {
            match prop {
                PropOrSpread::Spread(s) => {
                    let name = entity_name(&s.expr)?;
                    keys.extend(self.value_keys(scope?, &name)?);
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
}

fn prop_name(key: &PropName) -> Option<String> {
    match key {
        PropName::Ident(i) => Some(i.sym.to_string()),
        PropName::Str(s) => Some(s.value.to_string_lossy().into_owned()),
        _ => None,
    }
}

/// `a.b.c` for a value whose type is the one its name declares: through
/// `without_wrappers` only, so a cast (`...(A as T)`) is not followed.
fn entity_name(expr: &Expr) -> Option<String> {
    match without_wrappers(expr) {
        Expr::Ident(i) => Some(i.sym.to_string()),
        Expr::Member(m) => {
            let MemberProp::Ident(prop) = &m.prop else {
                return None;
            };
            Some(format!("{}.{}", entity_name(&m.obj)?, prop.sym))
        }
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
