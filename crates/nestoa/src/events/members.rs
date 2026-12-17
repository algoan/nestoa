//! The declared types of values, followed through the classes and
//! interfaces that declare their members, for calls on them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use swc_ecma_ast::{Callee, Expr, MemberProp, TsEntityName, TsType, TsTypeElement};
use swc_ecma_visit::{Visit, VisitWith};

use super::infer::{awaited, reads_any};
use super::publishers::member_key;
use super::scope::{Binding, Scope, declared_type};
use super::{EventExtractor, MAX_INFERENCE_DEPTH, class_chain, class_fields, class_methods};
use crate::symbols::Symbol;

#[derive(Clone, Copy)]
enum Member {
    Field,
    Method,
}

impl EventExtractor<'_> {
    /// The declared return type of the function or method a call names, with
    /// the file declaring it.
    pub(super) fn call_return(
        &self,
        file: &Path,
        callee: &Callee,
        scope: &Scope,
        depth: usize,
    ) -> Option<(PathBuf, TsType)> {
        let Callee::Expr(callee) = callee else {
            return None;
        };
        match crate::constval::unwrap(callee) {
            Expr::Member(m) if matches!(&*m.obj, Expr::This(_)) => match &m.prop {
                MemberProp::Ident(name) => scope.methods.get(name.sym.as_ref())?.clone(),
                _ => None,
            },
            Expr::Member(m) => {
                let (decl_file, ty) = self.value_type(file, &m.obj, scope, depth + 1)?;
                self.member_type(&decl_file, &ty, &member_key(&m.prop)?, Member::Method)
            }
            _ => self.function_return(file, callee, scope),
        }
    }

    /// The type `expr` is declared with, with the file it is written in: a
    /// typed local or field, a property of one, `new T()`, or a call's
    /// declared return type.
    pub(super) fn value_type(
        &self,
        file: &Path,
        expr: &Expr,
        scope: &Scope,
        depth: usize,
    ) -> Option<(PathBuf, TsType)> {
        if depth > MAX_INFERENCE_DEPTH {
            return None;
        }
        match expr {
            Expr::Paren(p) => self.value_type(file, &p.expr, scope, depth),
            Expr::TsNonNull(n) => self.value_type(file, &n.expr, scope, depth),
            Expr::TsSatisfies(s) => self.value_type(file, &s.expr, scope, depth),
            Expr::TsAs(a) => written_in_member(file, &a.type_ann, scope),
            Expr::Await(a) => {
                let (decl_file, ty) = self.value_type(file, &a.arg, scope, depth)?;
                Some((decl_file, awaited(&ty).clone()))
            }
            Expr::Ident(i) => match scope.locals.get(i.sym.as_ref())?.as_ref()? {
                Binding::Type(ty) => written_in_member(file, ty, scope),
                Binding::Init(init) => self.value_type(file, init, scope, depth + 1),
            },
            Expr::Member(m) if matches!(&*m.obj, Expr::This(_)) => match &m.prop {
                MemberProp::Ident(name) => scope.fields.get(name.sym.as_ref())?.clone(),
                _ => None,
            },
            Expr::Member(m) => {
                let (decl_file, ty) = self.value_type(file, &m.obj, scope, depth + 1)?;
                self.member_type(&decl_file, &ty, &member_key(&m.prop)?, Member::Field)
            }
            Expr::New(n) if !reads_any(&n.callee, scope.locals) => {
                let Expr::Ident(id) = &*n.callee else {
                    return None;
                };
                let ty = TsType::TsTypeRef(swc_ecma_ast::TsTypeRef {
                    span: n.span,
                    type_name: TsEntityName::Ident(id.clone()),
                    type_params: n.type_args.clone(),
                });
                Some((file.to_path_buf(), ty))
            }
            Expr::Call(c) => self.call_return(file, &c.callee, scope, depth + 1),
            _ => None,
        }
    }

    /// The declared type of the field `name`, or the declared return type of
    /// the method `name`, of the class or interface `ty` refers to, inherited
    /// members included. `None` when it depends on a type parameter, whose
    /// argument is not followed.
    fn member_type(
        &self,
        file: &Path,
        ty: &TsType,
        name: &str,
        kind: Member,
    ) -> Option<(PathBuf, TsType)> {
        let type_name = referenced_name(ty)?;
        let (decl_file, symbol) = self.project.resolve(file, &type_name)?;
        let mut walked = HashSet::new();
        self.symbol_member(&decl_file, &symbol, name, kind, &mut walked)
    }

    fn symbol_member(
        &self,
        file: &Path,
        symbol: &Symbol,
        name: &str,
        kind: Member,
        walked: &mut HashSet<(PathBuf, String)>,
    ) -> Option<(PathBuf, TsType)> {
        if !walked.insert((file.to_path_buf(), symbol.name())) {
            return None;
        }
        match symbol {
            Symbol::Class(class) => {
                let chain = class_chain(self.project, file, class);
                let found = match kind {
                    Member::Field => class_fields(&chain).remove(name),
                    Member::Method => class_methods(&chain).remove(name),
                }??;
                let mut params = HashSet::new();
                for (_, c) in &chain {
                    params.extend(c.type_params.iter().flat_map(|p| type_param_names(p)));
                    // A method's own type parameters are in scope of its return type.
                    for member in &c.body {
                        if let swc_ecma_ast::ClassMember::Method(m) = member
                            && crate::routes::prop_name_text(&m.key) == name
                        {
                            let own = m.function.type_params.as_deref();
                            params.extend(own.into_iter().flat_map(type_param_names));
                        }
                    }
                }
                (!mentions(&found.1, &params)).then_some(found)
            }
            Symbol::Interface(interface) => {
                let mut params: HashSet<String> = interface
                    .decls()
                    .flat_map(|d| d.type_params.as_deref())
                    .flat_map(type_param_names)
                    .collect();
                let elements: Vec<&TsTypeElement> =
                    interface.decls().flat_map(|d| &d.body.body).collect();
                let own = match kind {
                    Member::Field => elements.iter().find_map(|el| match el {
                        TsTypeElement::TsPropertySignature(p) if key_is(&p.key, name) => Some(
                            p.type_ann
                                .as_ref()
                                .map(|t| declared_type(&t.type_ann, p.optional)),
                        ),
                        _ => None,
                    }),
                    Member::Method => {
                        let signatures: Vec<_> = elements
                            .iter()
                            .filter_map(|el| match el {
                                TsTypeElement::TsMethodSignature(m) if key_is(&m.key, name) => {
                                    Some(m)
                                }
                                _ => None,
                            })
                            .collect();
                        for m in &signatures {
                            params.extend(
                                m.type_params
                                    .as_deref()
                                    .into_iter()
                                    .flat_map(type_param_names),
                            );
                        }
                        (!signatures.is_empty()).then(|| {
                            super::callable_return(
                                signatures.iter().map(|m| (false, m.type_ann.as_deref())),
                            )
                            .cloned()
                        })
                    }
                };
                match own {
                    Some(ty) => {
                        let ty = ty?;
                        (!mentions(&ty, &params)).then(|| (file.to_path_buf(), ty))
                    }
                    None => interface
                        .decls()
                        .flat_map(|d| &d.extends)
                        .find_map(|parent| {
                            let parent_name = crate::constval::dotted_name(&parent.expr)?;
                            let (parent_file, parent) = self.project.resolve(file, &parent_name)?;
                            self.symbol_member(&parent_file, &parent, name, kind, walked)
                        }),
                }
            }
            _ => None,
        }
    }
}

/// A type written in the member, unless it names a class or other binding
/// the member declares, which shadows the module's declaration of that name.
fn written_in_member(file: &Path, ty: &TsType, scope: &Scope) -> Option<(PathBuf, TsType)> {
    let locals: HashSet<String> = scope.locals.keys().cloned().collect();
    (!mentions(ty, &locals)).then(|| (file.to_path_buf(), ty.clone()))
}

/// The name of the type `ty` refers to, `| undefined` and `| null` aside.
fn referenced_name(ty: &TsType) -> Option<String> {
    use swc_ecma_ast::{TsKeywordTypeKind, TsUnionOrIntersectionType};
    match ty {
        TsType::TsTypeRef(r) => Some(entity_text(&r.type_name)),
        TsType::TsParenthesizedType(p) => referenced_name(&p.type_ann),
        TsType::TsUnionOrIntersectionType(TsUnionOrIntersectionType::TsUnionType(u)) => {
            let mut defined = u.types.iter().filter(|t| {
                !matches!(&***t, TsType::TsKeywordType(k)
                    if matches!(k.kind, TsKeywordTypeKind::TsUndefinedKeyword | TsKeywordTypeKind::TsNullKeyword))
            });
            match (defined.next(), defined.next()) {
                (Some(only), None) => referenced_name(only),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `Ns.Name` as written.
fn entity_text(name: &TsEntityName) -> String {
    match name {
        TsEntityName::Ident(i) => i.sym.to_string(),
        TsEntityName::TsQualifiedName(q) => format!("{}.{}", entity_text(&q.left), q.right.sym),
    }
}

fn key_is(key: &Expr, name: &str) -> bool {
    match key {
        Expr::Ident(i) => i.sym == name,
        Expr::Lit(swc_ecma_ast::Lit::Str(s)) => s.value == name,
        _ => false,
    }
}

fn type_param_names(params: &swc_ecma_ast::TsTypeParamDecl) -> impl Iterator<Item = String> + '_ {
    params.params.iter().map(|p| p.name.sym.to_string())
}

/// Whether `ty` refers to one of the type parameters `params`, or to `this`.
fn mentions(ty: &TsType, params: &HashSet<String>) -> bool {
    struct Mentions<'p>(&'p HashSet<String>, bool);
    impl Visit for Mentions<'_> {
        fn visit_ts_type_ref(&mut self, r: &swc_ecma_ast::TsTypeRef) {
            if let TsEntityName::Ident(i) = &r.type_name {
                self.1 |= self.0.contains(i.sym.as_ref());
            }
            r.visit_children_with(self);
        }
        fn visit_ts_this_type(&mut self, _: &swc_ecma_ast::TsThisType) {
            self.1 = true;
        }
    }
    let mut found = Mentions(params, false);
    ty.visit_with(&mut found);
    found.1
}
