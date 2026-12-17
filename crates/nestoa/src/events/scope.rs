//! The names a class member binds, and the calls it makes.

use std::collections::{HashMap, HashSet};

use swc_common::Spanned;
use swc_ecma_ast::{CallExpr, Callee, Class, Expr, Pat, TsParamPropParam, TsType, VarDeclarator};
use swc_ecma_visit::{Visit, VisitWith};

use super::Declared;

/// The type of a binding declared `ty`, `T | undefined` when declared with
/// `?`: it lowers to the same schema, and admits `undefined`.
pub(super) fn declared_type(ty: &TsType, optional: bool) -> TsType {
    use swc_ecma_ast::{TsKeywordType, TsKeywordTypeKind, TsUnionOrIntersectionType, TsUnionType};
    if !optional {
        return ty.clone();
    }
    TsType::TsUnionOrIntersectionType(TsUnionOrIntersectionType::TsUnionType(TsUnionType {
        span: ty.span(),
        types: vec![
            Box::new(ty.clone()),
            Box::new(TsType::TsKeywordType(TsKeywordType {
                span: ty.span(),
                kind: TsKeywordTypeKind::TsUndefinedKeyword,
            })),
        ],
    }))
}

pub(super) struct Scope<'s> {
    /// `None` for a name bound more than once in the member.
    pub(super) locals: &'s HashMap<String, Option<Binding>>,
    pub(super) fields: &'s HashMap<String, Declared>,
    /// The declared return type of each method of the class.
    pub(super) methods: &'s HashMap<String, Declared>,
    /// The type names the member and its class declare.
    pub(super) types: &'s HashSet<String>,
    /// The fields typed with a type parameter of the class declaring them.
    pub(super) generic_fields: &'s HashSet<String>,
}

#[derive(Clone)]
pub(super) enum Binding {
    Type(TsType),
    Init(Expr),
}

/// The calls in a member, and the names it binds — parameters and
/// variables, of nested functions too — with what they are declared with.
/// Scopes are not told apart: a name bound twice is ambiguous.
#[derive(Default)]
pub(super) struct MemberScan {
    pub(super) calls: Vec<CallExpr>,
    pub(super) bindings: HashMap<String, Option<Binding>>,
    /// Type parameters, and local interfaces, type aliases and enums.
    pub(super) types: HashSet<String>,
}

impl MemberScan {
    fn declarator(&mut self, d: &VarDeclarator, constant: bool) {
        let Pat::Ident(i) = &d.name else {
            return self.bind_pat(&d.name);
        };
        let binding = match (&i.type_ann, &d.init) {
            (Some(t), _) => Some(Binding::Type((*t.type_ann).clone())),
            (None, Some(init)) if constant => Some(Binding::Init((**init).clone())),
            _ => None,
        };
        self.bind(i.id.sym.to_string(), binding);
    }

    fn bind(&mut self, name: String, binding: Option<Binding>) {
        self.bindings
            .entry(name)
            .and_modify(|b| *b = None)
            .or_insert(binding);
    }

    fn bind_pat(&mut self, pat: &Pat) {
        match pat {
            Pat::Ident(i) => self.bind(
                i.id.sym.to_string(),
                i.type_ann
                    .as_ref()
                    .map(|t| Binding::Type(declared_type(&t.type_ann, i.id.optional))),
            ),
            Pat::Assign(a) => self.bind_pat(&a.left),
            // Destructured names shadow too, of a type not inferred.
            Pat::Array(a) => a.elems.iter().flatten().for_each(|p| self.bind_pat(p)),
            Pat::Rest(r) => self.bind_pat(&r.arg),
            Pat::Object(o) => {
                for prop in &o.props {
                    match prop {
                        swc_ecma_ast::ObjectPatProp::KeyValue(kv) => self.bind_pat(&kv.value),
                        swc_ecma_ast::ObjectPatProp::Assign(a) => {
                            self.bind(a.key.sym.to_string(), None)
                        }
                        swc_ecma_ast::ObjectPatProp::Rest(r) => self.bind_pat(&r.arg),
                    }
                }
            }
            _ => {}
        }
    }
}

impl Visit for MemberScan {
    fn visit_call_expr(&mut self, c: &CallExpr) {
        self.calls.push(c.clone());
        c.visit_children_with(self);
    }

    /// `a?.b(…)` and `a.b?.(…)`, as a plain call.
    fn visit_opt_call(&mut self, c: &swc_ecma_ast::OptCall) {
        self.calls.push(CallExpr {
            span: c.span,
            ctxt: c.ctxt,
            callee: Callee::Expr(c.callee.clone()),
            args: c.args.clone(),
            type_args: c.type_args.clone(),
        });
        c.visit_children_with(self);
    }

    fn visit_var_decl(&mut self, v: &swc_ecma_ast::VarDecl) {
        // A `let` or `var` may be reassigned: its initializer isn't its value.
        let constant = v.kind == swc_ecma_ast::VarDeclKind::Const;
        for d in &v.decls {
            self.declarator(d, constant);
        }
        v.visit_children_with(self);
    }

    fn visit_catch_clause(&mut self, c: &swc_ecma_ast::CatchClause) {
        if let Some(p) = &c.param {
            self.bind_pat(p);
        }
        c.visit_children_with(self);
    }

    fn visit_fn_decl(&mut self, f: &swc_ecma_ast::FnDecl) {
        self.bind(f.ident.sym.to_string(), None);
        f.visit_children_with(self);
    }

    fn visit_ts_type_param(&mut self, p: &swc_ecma_ast::TsTypeParam) {
        self.types.insert(p.name.sym.to_string());
        p.visit_children_with(self);
    }

    fn visit_ts_interface_decl(&mut self, d: &swc_ecma_ast::TsInterfaceDecl) {
        self.types.insert(d.id.sym.to_string());
        d.visit_children_with(self);
    }

    fn visit_ts_type_alias_decl(&mut self, d: &swc_ecma_ast::TsTypeAliasDecl) {
        self.types.insert(d.id.sym.to_string());
        d.visit_children_with(self);
    }

    fn visit_ts_enum_decl(&mut self, d: &swc_ecma_ast::TsEnumDecl) {
        self.types.insert(d.id.sym.to_string());
        d.visit_children_with(self);
    }

    fn visit_class_decl(&mut self, c: &swc_ecma_ast::ClassDecl) {
        self.bind(c.ident.sym.to_string(), None);
    }

    /// A nested class has its own `this`, whose fields are not read.
    fn visit_class(&mut self, _: &Class) {}

    fn visit_param(&mut self, p: &swc_ecma_ast::Param) {
        self.bind_pat(&p.pat);
        p.visit_children_with(self);
    }

    /// A constructor parameter property is a parameter too.
    fn visit_ts_param_prop(&mut self, p: &swc_ecma_ast::TsParamProp) {
        match &p.param {
            TsParamPropParam::Ident(i) => self.bind_pat(&Pat::Ident(i.clone())),
            TsParamPropParam::Assign(a) => self.bind_pat(&a.left),
        }
        p.visit_children_with(self);
    }

    fn visit_arrow_expr(&mut self, a: &swc_ecma_ast::ArrowExpr) {
        for p in &a.params {
            self.bind_pat(p);
        }
        a.visit_children_with(self);
    }
}
