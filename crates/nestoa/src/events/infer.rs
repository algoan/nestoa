//! The type inferred for an expression a publish call sends.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use swc_common::Spanned;
use swc_ecma_ast::{Callee, Expr, Lit, MemberProp, TsEntityName, TsType};
use swc_ecma_visit::{Visit, VisitWith};

use super::publishers::member_key;
use super::scope::{Binding, Scope};
use super::{EventExtractor, MAX_INFERENCE_DEPTH};
use crate::symbols::Symbol;

impl<'a> EventExtractor<'a> {
    /// The type TypeScript infers for `expr`, as far as declared types reach:
    /// literals, `as` assertions, `new` expressions, locals, parameters and
    /// fields with a type, and object and array literals of those. `root`: the
    /// expression is the whole message payload.
    pub(super) fn expr_schema(
        &mut self,
        file: &Path,
        expr: &Expr,
        scope: &Scope,
        depth: usize,
        root: bool,
    ) -> Value {
        if depth > MAX_INFERENCE_DEPTH {
            return self.unresolved_expr(file, expr);
        }
        match expr {
            Expr::Paren(p) => self.expr_schema(file, &p.expr, scope, depth, root),
            Expr::Await(a) => self.expr_schema(file, &a.arg, scope, depth, root),
            Expr::TsNonNull(n) => self.expr_schema(file, &n.expr, scope, depth, root),
            Expr::TsSatisfies(s) => self.expr_schema(file, &s.expr, scope, depth, root),
            Expr::TsAs(a) => self.type_schema(file, &a.type_ann, root),
            Expr::TsTypeAssertion(a) => self.type_schema(file, &a.type_ann, root),
            Expr::Lit(Lit::Null(_)) => json!({ "type": "null" }),
            Expr::Lit(_) | Expr::Tpl(_) | Expr::Unary(_) => {
                self.schema_ctx().initializer_schema(file, expr)
            }
            Expr::Ident(i) if i.sym == "undefined" => Value::Null,
            Expr::Ident(i) => match scope.locals.get(i.sym.as_ref()) {
                Some(Some(Binding::Type(ty))) => self.type_schema(file, ty, root),
                Some(Some(Binding::Init(init))) => {
                    self.expr_schema(file, init, scope, depth + 1, root)
                }
                _ => self.unresolved_expr(file, expr),
            },
            Expr::Member(m) if matches!(&*m.obj, Expr::This(_)) => {
                let ty = match &m.prop {
                    MemberProp::Ident(name) => scope.fields.get(name.sym.as_ref()),
                    _ => None,
                };
                match ty {
                    Some(Some((decl_file, ty))) => self.type_schema(decl_file, ty, root),
                    _ => self.unresolved_expr(file, expr),
                }
            }
            Expr::Member(m) => self.member_schema(file, expr, &m.obj, &m.prop, scope, depth),
            Expr::OptChain(o) => match &*o.base {
                swc_ecma_ast::OptChainBase::Member(m) => {
                    self.member_schema(file, expr, &m.obj, &m.prop, scope, depth)
                }
                swc_ecma_ast::OptChainBase::Call(_) => self.unresolved_expr(file, expr),
            },
            Expr::New(n) => match crate::constval::dotted_name(&n.callee) {
                Some(_) if reads_any(&n.callee, scope.locals) => self.unresolved_expr(file, expr),
                Some(name) if name == "Date" => self.schema_ctx().initializer_schema(file, expr),
                Some(_) => match (&*n.callee, &n.type_args) {
                    (_, None) => {
                        let name = crate::constval::dotted_name(&n.callee).unwrap_or_default();
                        self.schema_ctx().named_type_to_schema(file, &name)
                    }
                    // `new Box<number>(1)`: the type argument written is kept.
                    (Expr::Ident(id), Some(args)) => {
                        let ty = TsType::TsTypeRef(swc_ecma_ast::TsTypeRef {
                            span: n.span,
                            type_name: TsEntityName::Ident(id.clone()),
                            type_params: Some(args.clone()),
                        });
                        self.schema_ctx().ts_type_to_schema(file, &ty)
                    }
                    _ => self.unresolved_expr(file, expr),
                },
                None => self.unresolved_expr(file, expr),
            },
            Expr::Call(c) => {
                let method = match &c.callee {
                    Callee::Expr(callee) => match crate::constval::unwrap(callee) {
                        Expr::Member(m) if matches!(&*m.obj, Expr::This(_)) => match &m.prop {
                            MemberProp::Ident(name) => scope.methods.get(name.sym.as_ref()),
                            _ => None,
                        },
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(Some((decl_file, ty))) = method {
                    return self.type_schema(decl_file, ty, root);
                }
                match self.function_return(file, &c.callee, scope) {
                    Some((decl_file, ty)) => self.type_schema(&decl_file, &ty, root),
                    None => self.unresolved_expr(file, expr),
                }
            }
            Expr::Object(o) => self.object_schema(file, o, scope, depth),
            Expr::Array(a) => {
                let mut items: Vec<Value> = Vec::new();
                for el in &a.elems {
                    let schema = match el {
                        Some(el) if el.spread.is_some() => return self.unresolved_expr(file, expr),
                        Some(el) => {
                            if self.may_be_undefined(file, &el.expr, scope, depth + 1) {
                                let null = json!({ "type": "null" });
                                if !items.contains(&null) {
                                    items.push(null);
                                }
                            }
                            self.expr_schema(file, &el.expr, scope, depth + 1, false)
                        }
                        None => Value::Null,
                    };
                    // JSON writes a hole or `undefined` element as `null`.
                    let schema = if schema.is_null() {
                        json!({ "type": "null" })
                    } else {
                        schema
                    };
                    if !items.contains(&schema) {
                        items.push(schema);
                    }
                }
                match items.len() {
                    0 => json!({ "type": "array" }),
                    1 => json!({ "type": "array", "items": items.remove(0) }),
                    _ => json!({ "type": "array", "items": { "anyOf": items } }),
                }
            }
            Expr::Cond(c) => {
                let mut branches = Vec::new();
                for e in [&c.cons, &c.alt] {
                    let schema = self.expr_schema(file, e, scope, depth + 1, root);
                    if !schema.is_null() && !branches.contains(&schema) {
                        branches.push(schema);
                    }
                }
                match branches.len() {
                    0 => Value::Null,
                    1 => branches.remove(0),
                    _ => json!({ "anyOf": branches }),
                }
            }
            _ => self.unresolved_expr(file, expr),
        }
    }

    /// The declared return type of the function a call names, with the file
    /// declaring it: a function declaration, or a `const` arrow function.
    fn function_return(
        &self,
        file: &Path,
        callee: &Callee,
        scope: &Scope,
    ) -> Option<(PathBuf, TsType)> {
        let Callee::Expr(callee) = callee else {
            return None;
        };
        let Expr::Ident(name) = crate::constval::unwrap(callee) else {
            return None;
        };
        if scope.locals.contains_key(name.sym.as_ref()) {
            return None;
        }
        if let Some((decl_file, f)) = self.project.resolve_function(file, &name.sym) {
            return Some((decl_file, f.return_type()?.clone()));
        }
        let (decl_file, c) = self.project.resolve_const(file, &name.sym)?;
        let ty = match crate::constval::unwrap(c.init()) {
            Expr::Arrow(a) => a.return_type.as_deref(),
            Expr::Fn(f) => f.function.return_type.as_deref(),
            _ => None,
        }?;
        Some((decl_file, (*ty.type_ann).clone()))
    }

    /// `obj.prop`: the property's schema in the object `obj` has.
    fn member_schema(
        &mut self,
        file: &Path,
        expr: &Expr,
        obj: &Expr,
        prop: &MemberProp,
        scope: &Scope,
        depth: usize,
    ) -> Value {
        let key = member_key(prop);
        // An enum member in a mutable position widens to its enum.
        if let Some(owner) = crate::constval::dotted_name(obj)
            && !scope
                .locals
                .contains_key(owner.split('.').next().unwrap_or_default())
            && let Some((_, Symbol::Enum(_))) = self.project.resolve(file, &owner)
        {
            return self.schema_ctx().named_type_to_schema(file, &owner);
        }
        let object = self.expr_schema(file, obj, scope, depth + 1, false);
        key.and_then(|k| self.components.property(&object, &k))
            .unwrap_or_else(|| self.unresolved_expr(file, expr))
    }

    /// The type a local or field `expr` is declared with, with its file.
    fn declared_of(&self, file: &Path, expr: &Expr, scope: &Scope) -> Option<(PathBuf, TsType)> {
        match crate::constval::unwrap(expr) {
            Expr::Ident(i) => match scope.locals.get(i.sym.as_ref()) {
                Some(Some(Binding::Type(ty))) => Some((file.to_path_buf(), ty.clone())),
                _ => None,
            },
            Expr::Member(m) if matches!(&*m.obj, Expr::This(_)) => match &m.prop {
                MemberProp::Ident(name) => scope.fields.get(name.sym.as_ref())?.clone(),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `expr` may evaluate to `undefined`, which leaves the property
    /// holding it out of the message.
    pub(super) fn may_be_undefined(
        &mut self,
        file: &Path,
        expr: &Expr,
        scope: &Scope,
        depth: usize,
    ) -> bool {
        if depth > MAX_INFERENCE_DEPTH {
            return false;
        }
        match expr {
            Expr::Paren(p) => self.may_be_undefined(file, &p.expr, scope, depth),
            Expr::Await(a) => match self.declared_of(file, &a.arg, scope) {
                Some((decl_file, ty)) => {
                    self.schema_ctx()
                        .admits_undefined(&decl_file, awaited(&ty), 0)
                }
                None => self.may_be_undefined(file, &a.arg, scope, depth),
            },
            Expr::TsSatisfies(s) => self.may_be_undefined(file, &s.expr, scope, depth),
            Expr::TsAs(a) => self.schema_ctx().admits_undefined(file, &a.type_ann, 0),
            Expr::Ident(i) if i.sym == "undefined" => true,
            Expr::Ident(i) => match scope.locals.get(i.sym.as_ref()) {
                Some(Some(Binding::Type(ty))) => self.schema_ctx().admits_undefined(file, ty, 0),
                Some(Some(Binding::Init(init))) => {
                    self.may_be_undefined(file, init, scope, depth + 1)
                }
                _ => false,
            },
            Expr::Cond(c) => {
                self.may_be_undefined(file, &c.cons, scope, depth + 1)
                    || self.may_be_undefined(file, &c.alt, scope, depth + 1)
            }
            Expr::OptChain(_) => true,
            Expr::Call(c) => {
                let method = match &c.callee {
                    Callee::Expr(callee) => match crate::constval::unwrap(callee) {
                        Expr::Member(m) if matches!(&*m.obj, Expr::This(_)) => match &m.prop {
                            MemberProp::Ident(name) => {
                                scope.methods.get(name.sym.as_ref()).cloned()
                            }
                            _ => None,
                        },
                        _ => None,
                    },
                    _ => None,
                };
                let returned = match method {
                    Some(declared) => declared,
                    None => self.function_return(file, &c.callee, scope),
                };
                returned.is_some_and(|(decl_file, ty)| {
                    self.schema_ctx()
                        .admits_undefined(&decl_file, awaited(&ty), 0)
                })
            }
            Expr::Member(m) => match (&*m.obj, &m.prop) {
                (Expr::This(_), MemberProp::Ident(name)) => {
                    match scope.fields.get(name.sym.as_ref()) {
                        Some(Some((decl_file, ty))) => {
                            self.schema_ctx().admits_undefined(decl_file, ty, 0)
                        }
                        _ => false,
                    }
                }
                (obj, prop) => {
                    let Some(name) = member_key(prop) else {
                        return false;
                    };
                    let object = self.expr_schema(file, obj, scope, depth + 1, false);
                    self.components.flatten(&object).is_some_and(|o| {
                        o.get("properties").is_some_and(|p| p.get(&name).is_some())
                            && !o
                                .get("required")
                                .and_then(Value::as_array)
                                .is_some_and(|r| r.iter().any(|k| k == name.as_str()))
                    })
                }
            },
            _ => false,
        }
    }

    /// An expression whose type is not inferred, marked with its source text.
    pub(super) fn unresolved_expr(&self, file: &Path, expr: &Expr) -> Value {
        const MAX_EXCERPT: usize = 80;
        let text = self
            .project
            .files
            .get(file)
            .and_then(|f| f.text(expr.span()))
            .unwrap_or_else(|| "expression".to_string());
        let text = match text.char_indices().nth(MAX_EXCERPT) {
            Some((end, _)) => format!("{}…", &text[..end]),
            None => text,
        };
        json!({ "x-unresolved": text })
    }
}

/// Whether `expr` reads any of `locals`, which shadow the module's names.
pub(super) fn reads_any(expr: &Expr, locals: &HashMap<String, Option<Binding>>) -> bool {
    struct Reads<'l>(&'l HashMap<String, Option<Binding>>, bool);
    impl Visit for Reads<'_> {
        fn visit_ident(&mut self, i: &swc_ecma_ast::Ident) {
            self.1 |= self.0.contains_key(i.sym.as_ref());
        }
    }
    let mut reads = Reads(locals, false);
    expr.visit_with(&mut reads);
    reads.1
}

/// The type a `Promise<T>` resolves to, else `ty`.
fn awaited(ty: &TsType) -> &TsType {
    match ty {
        TsType::TsTypeRef(r) if entity_last(&r.type_name) == "Promise" => r
            .type_params
            .as_ref()
            .and_then(|a| a.params.first())
            .map_or(ty, |t| awaited(t)),
        _ => ty,
    }
}

/// The name of the type `ty` refers to, `| undefined` and `| null` aside.
pub(super) fn defined_type_name(ty: &TsType) -> Option<String> {
    use swc_ecma_ast::{TsKeywordTypeKind, TsUnionOrIntersectionType};
    match ty {
        TsType::TsTypeRef(r) => Some(entity_last(&r.type_name)),
        TsType::TsParenthesizedType(p) => defined_type_name(&p.type_ann),
        TsType::TsUnionOrIntersectionType(TsUnionOrIntersectionType::TsUnionType(u)) => {
            let mut defined = u.types.iter().filter(|t| {
                !matches!(&***t, TsType::TsKeywordType(k)
                    if matches!(k.kind, TsKeywordTypeKind::TsUndefinedKeyword | TsKeywordTypeKind::TsNullKeyword))
            });
            match (defined.next(), defined.next()) {
                (Some(only), None) => defined_type_name(only),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The last segment of `Ns.Name`.
pub(super) fn entity_last(name: &TsEntityName) -> String {
    match name {
        TsEntityName::Ident(i) => i.sym.to_string(),
        TsEntityName::TsQualifiedName(q) => q.right.sym.to_string(),
    }
}
