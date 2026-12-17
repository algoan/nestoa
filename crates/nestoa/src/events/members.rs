//! The declared types of values, followed through the classes and
//! interfaces that declare their members, for calls on them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use swc_common::BytePos;
use swc_ecma_ast::{
    Callee, Class, ClassMember, Expr, MemberProp, ParamOrTsParamProp, TsEntityName,
    TsFnOrConstructorType, TsParamPropParam, TsType, TsTypeElement,
};
use swc_ecma_visit::{Visit, VisitWith};

use super::infer::{awaited, reads_any};
use super::publishers::member_key;
use super::scope::{Binding, Scope, declared_type};
use super::{EventExtractor, MAX_INFERENCE_DEPTH, class_chain, class_fields, class_methods};
use crate::routes::prop_name_text;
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
            Expr::TsTypeAssertion(a) => written_in_member(file, &a.type_ann, scope),
            Expr::Await(a) => {
                let (decl_file, ty) = self.value_type(file, &a.arg, scope, depth)?;
                Some((decl_file, awaited(&ty).clone()))
            }
            Expr::Ident(i) => match scope.locals.get(i.sym.as_ref())?.as_ref()? {
                Binding::Type(ty) => written_in_member(file, ty, scope),
                Binding::Init(init) => self.value_type(file, init, scope, depth + 1),
            },
            Expr::Member(m) if matches!(&*m.obj, Expr::This(_)) => match &m.prop {
                MemberProp::Ident(name) => {
                    if scope.generic_fields.contains(name.sym.as_ref()) {
                        return None;
                    }
                    scope.fields.get(name.sym.as_ref())?.clone()
                }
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
        walked: &mut HashSet<(PathBuf, BytePos)>,
    ) -> Option<(PathBuf, TsType)> {
        match symbol {
            Symbol::Class(class) => {
                let chain = class_chain(self.project, file, class);
                // The nearest class declaring `name` hides it in the ones it extends.
                let owner = chain.iter().position(|(_, c)| class_declares(c, name))?;
                let own = &chain[owner..=owner];
                let found = match kind {
                    Member::Field => class_fields(own).remove(name),
                    Member::Method => class_methods(own).remove(name),
                }??;
                let class = &own[0].1;
                let mut params: HashSet<String> = class
                    .type_params
                    .iter()
                    .flat_map(|p| type_param_names(p))
                    .collect();
                for member in &class.body {
                    if let ClassMember::Method(m) = member
                        && prop_name_text(&m.key) == name
                    {
                        let generics = m.function.type_params.as_deref();
                        params.extend(generics.into_iter().flat_map(type_param_names));
                    }
                }
                (!mentions(&found.1, &params)).then_some(found)
            }
            Symbol::Interface(interface) => {
                if !walked.insert((file.to_path_buf(), interface.span.lo)) {
                    return None;
                }
                let mut params: HashSet<String> = interface
                    .decls()
                    .flat_map(|d| d.type_params.as_deref())
                    .flat_map(type_param_names)
                    .collect();
                let elements: Vec<&TsTypeElement> =
                    interface.decls().flat_map(|d| &d.body.body).collect();
                let property = elements.iter().find_map(|el| match el {
                    TsTypeElement::TsPropertySignature(p) if key_is(&p.key, p.computed, name) => {
                        Some(p)
                    }
                    _ => None,
                });
                let methods: Vec<_> = elements
                    .iter()
                    .filter_map(|el| match el {
                        TsTypeElement::TsMethodSignature(m) if key_is(&m.key, m.computed, name) => {
                            Some(m)
                        }
                        _ => None,
                    })
                    .collect();
                let own = match (property, kind) {
                    (Some(p), Member::Field) => Some(
                        p.type_ann
                            .as_ref()
                            .map(|t| declared_type(&t.type_ann, p.optional)),
                    ),
                    // A property holding a function hides an inherited method too.
                    (Some(p), Member::Method) => Some(p.type_ann.as_ref().and_then(|t| {
                        let TsType::TsFnOrConstructorType(TsFnOrConstructorType::TsFnType(f)) =
                            &*t.type_ann
                        else {
                            return None;
                        };
                        let generics = f.type_params.as_deref();
                        params.extend(generics.into_iter().flat_map(type_param_names));
                        Some((*f.type_ann.type_ann).clone())
                    })),
                    (None, _) if methods.is_empty() => None,
                    (None, Member::Field) => Some(None),
                    (None, Member::Method) => {
                        for m in &methods {
                            let generics = m.type_params.as_deref();
                            params.extend(generics.into_iter().flat_map(type_param_names));
                        }
                        Some(
                            super::callable_return(
                                methods.iter().map(|m| (false, m.type_ann.as_deref())),
                            )
                            .cloned(),
                        )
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

/// Whether a class declares the instance member `name`: a field, a
/// constructor parameter property, a method or an accessor.
fn class_declares(class: &Class, name: &str) -> bool {
    class.body.iter().any(|member| match member {
        ClassMember::ClassProp(p) => !p.is_static && prop_name_text(&p.key) == name,
        ClassMember::Method(m) => !m.is_static && prop_name_text(&m.key) == name,
        ClassMember::Constructor(c) => c.params.iter().any(|p| match p {
            ParamOrTsParamProp::TsParamProp(p) => match &p.param {
                TsParamPropParam::Ident(i) => i.id.sym == name,
                TsParamPropParam::Assign(a) => a.left.as_ident().is_some_and(|i| i.id.sym == name),
            },
            ParamOrTsParamProp::Param(_) => false,
        }),
        _ => false,
    })
}

/// A type written in the member, unless the type its members are looked up
/// on is a class, a type parameter or another type the member or its class
/// declares, which shadows the module's declaration of that name.
fn written_in_member(file: &Path, ty: &TsType, scope: &Scope) -> Option<(PathBuf, TsType)> {
    let mut shadowing: HashSet<String> = scope.locals.keys().cloned().collect();
    shadowing.extend(scope.types.iter().cloned());
    (!looked_up_on_any(ty, &shadowing)).then(|| (file.to_path_buf(), ty.clone()))
}

/// The fields of a class, inherited ones included, whose members are looked
/// up on a type parameter of the class declaring them, which is not followed.
pub(super) fn generic_fields(chain: &[(PathBuf, Class)]) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut generic = HashSet::new();
    for (i, (_, class)) in chain.iter().enumerate() {
        let params: HashSet<String> = class
            .type_params
            .iter()
            .flat_map(|p| type_param_names(p))
            .collect();
        for (name, declared) in class_fields(&chain[i..=i]) {
            let typed_generic = declared.is_some_and(|(_, ty)| looked_up_on_any(&ty, &params));
            if seen.insert(name.clone()) && typed_generic {
                generic.insert(name);
            }
        }
    }
    generic
}

/// Whether the type a value of type `ty` has its members looked up on,
/// awaited or not, is one of `names`. Type arguments are not: a member whose
/// type depends on them is left unresolved anyway.
fn looked_up_on_any(ty: &TsType, names: &HashSet<String>) -> bool {
    [ty, awaited(ty)]
        .into_iter()
        .filter_map(referenced_name)
        .any(|n| names.contains(n.split('.').next().unwrap_or_default()))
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

/// Whether an interface member's key is `name`; a computed key only when it
/// is a string literal.
fn key_is(key: &Expr, computed: bool, name: &str) -> bool {
    match key {
        Expr::Ident(i) => !computed && i.sym == name,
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
