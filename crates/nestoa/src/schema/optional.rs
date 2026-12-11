//! Whether a type admits `undefined`, which makes the property it types optional.

use std::path::Path;

use swc_ecma_ast::{
    Expr, TsEntityName, TsKeywordTypeKind, TsType, TsTypeParamInstantiation,
    TsUnionOrIntersectionType,
};

use crate::symbols::Symbol;

use super::names::entity_name;
use super::{SchemaCtx, TypeBinding, TypeEnv};

impl<'a> SchemaCtx<'a> {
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
    pub(super) fn awaited_admits_undefined(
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
    pub(super) fn asserted_undefined(&self, file: &Path, init: &Expr) -> bool {
        match init {
            Expr::TsAs(a) => self.admits_undefined(file, &a.type_ann, 0),
            Expr::Paren(p) => self.asserted_undefined(file, &p.expr),
            _ => false,
        }
    }
}
