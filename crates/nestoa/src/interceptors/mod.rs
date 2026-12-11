//! NestJS interceptor handling.
//!
//! Interceptors can reshape the payload between the route handler and the wire.
//! NestJS types this with `NestInterceptor<In, Out>`, where `In` is the type the
//! handler returns and `Out` is what the client receives — so the *response*
//! transform is recoverable from the interceptor's `implements` clause. We
//! resolve the interceptor class, read those two type arguments, bind the
//! interceptor's generic parameters by unifying the handler's (Promise/Observable
//! unwrapped) return type against `In`, then lower `Out` as the response schema.
//!
//! Request-body reshaping (e.g. accepting a single object the handler sees as an
//! array) is done imperatively and is *not* in the type signature, so it is
//! driven by the `interceptors` config map instead.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::{Value, json};
use swc_ecma_ast::{
    Class, Decorator, Expr, TsArrayType, TsEntityName, TsKeywordTypeKind, TsType,
    TsUnionOrIntersectionType,
};

use swc_ecma_visit::{Visit, VisitWith};

use crate::config::{Config, RequestBodyTransform};
use crate::routes::RequestBody;
use crate::schema::{ComponentSchemas, SchemaCtx, TypeBinding, TypeEnv};
use crate::symbols::{Project, Symbol};

/// Collect the interceptor class names referenced by a single `@UseInterceptors(...)`
/// decorator, in declared order. Handles `new Foo(...)`, bare `Foo`, and arrays.
pub fn interceptor_class_names(d: &Decorator) -> Vec<String> {
    let mut names = Vec::new();
    if let Expr::Call(call) = &*d.expr {
        for arg in &call.args {
            collect_arg_names(&arg.expr, &mut names);
        }
    }
    names
}

fn collect_arg_names(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::New(n) => {
            if let Expr::Ident(i) = &*n.callee {
                out.push(i.sym.to_string());
            }
        }
        Expr::Ident(i) => out.push(i.sym.to_string()),
        Expr::Array(arr) => {
            for elem in arr.elems.iter().flatten() {
                collect_arg_names(&elem.expr, out);
            }
        }
        _ => {}
    }
}

/// Apply any configured request-body reshaping for the route's interceptors.
pub fn request_body_transform(
    config: &Config,
    interceptor_names: &[String],
    body: &mut RequestBody,
) {
    for name in interceptor_names {
        if let Some(cfg) = config.interceptors.get(name)
            && let Some(RequestBodyTransform::SingleOrArray) = cfg.request_body
        {
            let single = body.schema.clone();
            let array = json!({ "type": "array", "items": single.clone() });
            body.schema = json!({ "anyOf": [single, array] });
        }
    }
}

/// A configured response-schema override for the given route path, if any of the
/// route's interceptors declares one whose `whenPathEndsWith` matches the path
/// (or has no suffix condition). This covers interceptors whose transform is
/// runtime control flow the type signature can't express — e.g. a signing
/// interceptor that only rewrites the body when the URL ends in `/signed`, leaving
/// the sibling route (same interceptor, different array path) untouched.
///
/// Later interceptors in the list win, mirroring `rewrite_response`'s ordering.
/// Returned schema is cloned from config and inlined verbatim.
pub fn response_override(
    config: &Config,
    interceptor_names: &[String],
    path: &str,
) -> Option<Value> {
    let mut found = None;
    for name in interceptor_names {
        let Some(cfg) = config.interceptors.get(name) else {
            continue;
        };
        let Some(ov) = &cfg.response else { continue };
        let matches = match &ov.when_path_ends_with {
            Some(suffix) => path.ends_with(suffix.as_str()),
            None => true,
        };
        if matches {
            found = Some(ov.schema.clone());
        }
    }
    found
}

/// What a route's interceptors send instead of the handler's return value.
pub enum Rewrite {
    Schema(Value),
    /// A file, as `is_file` recognizes it.
    File,
    /// `void` or `undefined`: no body.
    Empty,
}

/// Compute the response after applying the route's interceptors, or `None`
/// to keep the handler's declared return type unchanged.
///
/// Interceptors are applied in declared order (class-level before method-level);
/// each matching interceptor's `Out` becomes the input type for the next. A
/// handler without a return annotation (`declared_return: None`) only takes an
/// interceptor whose `Out` does not depend on its `In`.
#[allow(clippy::too_many_arguments)]
pub fn rewrite_response(
    project: &Project,
    config: &Config,
    controller_file: &Path,
    declared_return: Option<&TsType>,
    interceptor_names: &[String],
    components: &mut ComponentSchemas,
    is_file: impl Fn(&Path, &TsType) -> bool,
) -> Option<Rewrite> {
    let mut current_ty = declared_return.map(|t| unwrap_async(t).clone());
    let mut current_file = controller_file.to_path_buf();
    let mut env: TypeEnv = HashMap::new();
    let mut matched = false;

    for name in interceptor_names {
        // Side-effect interceptors the user has told us to ignore.
        if config
            .interceptors
            .get(name)
            .map(|c| c.ignore)
            .unwrap_or(false)
        {
            continue;
        }
        // Resolve the interceptor class (may live in node_modules / a workspace lib).
        let Some((decl_file, Symbol::Class(class_decl))) = project.resolve(controller_file, name)
        else {
            continue;
        };
        let class = &*class_decl;
        let Some((in_ty, out_ty)) = nest_interceptor_args(class) else {
            continue;
        };
        // `NestInterceptor<any, any>` or `<any, Observable<any>>` (logging,
        // tracing) says nothing about the payload: keep what the earlier
        // interceptors made of it.
        if is_wildcard(unwrap_async(&out_ty)) {
            continue;
        }
        let params = type_param_names(class);

        // Bind the interceptor's generics from the current (incoming) type.
        let mut local_env: TypeEnv = HashMap::new();
        let accepted = match &current_ty {
            Some(current) => unify(&params, &in_ty, current, &current_file, &mut local_env),
            None => is_wildcard(&in_ty) || is_param(&params, &in_ty),
        };
        // `In` doesn't describe the incoming type, or doesn't bind every
        // parameter `Out` needs (`NestInterceptor<unknown, Envelope<T>>`):
        // leave it untransformed.
        let unbound: HashSet<String> = params
            .iter()
            .filter(|p| !local_env.contains_key(*p))
            .cloned()
            .collect();
        if !accepted || mentions_any(&out_ty, &unbound) {
            continue;
        }
        // `In` was matched against the previous interceptor's `Out`, so the
        // new bindings are read under that interceptor's bindings alone (a
        // chained `Box<B>` may bind `B` to its `A`), and replace them: this
        // `Out` names only its own parameters.
        let prior = (!env.is_empty()).then(|| std::rc::Rc::new(std::mem::take(&mut env)));
        for binding in local_env.values_mut() {
            binding.scope = prior.clone();
        }
        env = local_env;
        current_ty = Some(out_ty);
        current_file = decl_file;
        matched = true;
    }

    if !matched {
        return None;
    }
    // `NestInterceptor<T, T>` passes the handler's own value through.
    let (mut out_file, mut out_ty) = (current_file.clone(), current_ty.clone()?);
    let mut scope = Some(std::rc::Rc::new(env.clone()));
    for _ in 0..=interceptor_names.len() {
        let TsType::TsTypeRef(r) = unwrap_async(&out_ty) else {
            break;
        };
        let Some(binding) = ref_ident(&r.type_name)
            .filter(|_| r.type_params.is_none())
            .and_then(|n| scope.as_ref()?.get(&n).cloned())
        else {
            break;
        };
        (out_file, out_ty, scope) = (binding.origin_file, binding.ty, binding.scope);
    }
    if is_file(&out_file, &out_ty) {
        return Some(Rewrite::File);
    }
    if is_nullish(unwrap_async(&out_ty)) {
        return Some(Rewrite::Empty);
    }

    let mut ctx = SchemaCtx {
        project,
        components,
        type_env: Some(env),
        inline_generics: true,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &config.passthrough_types,
    };
    let schema = lower_inline(&mut ctx, &current_file, current_ty.as_ref()?);
    // `void` through an alias (`type NoContent = void`) lowers to nothing.
    if schema.is_null() {
        Some(Rewrite::Empty)
    } else if schema == json!({}) {
        None
    } else {
        Some(Rewrite::Schema(schema))
    }
}

/// Lower the (possibly generic) `Out` type. When it is a bare, *non-generic*
/// reference to a project type, inline that declaration's body under the active
/// substitution env rather than emitting a `$ref` to a shared named component.
/// A *generic* reference (e.g. `PaginatedData<T>` or `MultiStatusResponse<Omit<
/// T, ...>>`) is instead routed through the normal lowering, which — with the
/// env active — instantiates it: it binds the callee's own parameters to the
/// arguments and inlines per route, so distinct element types never collapse
/// onto a single component. Everything else (arrays, type literals, built-ins
/// such as `Omit`, unions, …) also uses the normal lowering.
fn lower_inline(ctx: &mut SchemaCtx, file: &Path, ty: &TsType) -> Value {
    if let TsType::TsTypeRef(r) = ty
        && r.type_params.is_none()
        && let Some(name) = ref_ident(&r.type_name)
        && let Some((decl_file, sym)) = ctx.project.resolve(file, &name)
    {
        return ctx.symbol_to_schema(&decl_file, &sym);
    }
    ctx.ts_type_to_schema(file, ty)
}

/// The `(In, Out)` type arguments of a class's `implements NestInterceptor<In, Out>`.
fn nest_interceptor_args(class: &Class) -> Option<(TsType, TsType)> {
    for imp in &class.implements {
        if let Expr::Ident(id) = &*imp.expr
            && &*id.sym == "NestInterceptor"
        {
            let args = imp.type_args.as_ref()?;
            let in_ty = args.params.first()?;
            let out_ty = args.params.get(1)?;
            return Some(((**in_ty).clone(), (**out_ty).clone()));
        }
    }
    None
}

/// The names of a class's generic type parameters, e.g. `{T}` for `class X<T>`.
fn type_param_names(class: &Class) -> HashSet<String> {
    let mut set = HashSet::new();
    if let Some(tp) = &class.type_params {
        for p in &tp.params {
            set.insert(p.name.sym.to_string());
        }
    }
    set
}

/// Peel wrappers off a handler return type until the payload type is exposed:
/// `Promise<...>` / `Observable<...>`, and nullish unions (`X | undefined` /
/// `X | null` / `X | void`, as commonly written on handlers that may 404).
/// A nullish union collapses to its sole non-nullish member; a genuine union of
/// several payload types is left intact for `unify` to reject. This mirrors the
/// way the schema lowerer treats `X | undefined` as just `X`, and is what lets
/// an interceptor whose handler returns `Promise<DataToPaginate<T> | undefined>`
/// still bind `T` and produce the transformed `PaginatedData<T>` response.
pub(crate) fn unwrap_async(ty: &TsType) -> &TsType {
    if let TsType::TsTypeRef(r) = ty
        && let Some(name) = ref_ident(&r.type_name)
        && (name == "Promise" || name == "Observable")
        && let Some(args) = &r.type_params
        && let Some(first) = args.params.first()
    {
        return unwrap_async(first);
    }
    if let TsType::TsUnionOrIntersectionType(TsUnionOrIntersectionType::TsUnionType(u)) = ty {
        let mut non_nullish = u.types.iter().filter(|t| !is_nullish(t));
        if let (Some(only), None) = (non_nullish.next(), non_nullish.next()) {
            return unwrap_async(only);
        }
    }
    ty
}

/// Whether a type is `undefined`, `null`, or `void` — union members that carry
/// no wire shape and are dropped when peeling a handler return type.
fn is_nullish(ty: &TsType) -> bool {
    matches!(
        ty,
        TsType::TsKeywordType(k) if matches!(
            k.kind,
            TsKeywordTypeKind::TsUndefinedKeyword
                | TsKeywordTypeKind::TsNullKeyword
                | TsKeywordTypeKind::TsVoidKeyword
        )
    )
}

/// Structurally unify an interceptor's `In` pattern against the concrete
/// incoming type, recording type-parameter bindings in `env`. Returns whether
/// the shapes are compatible. Handles bare param refs, arrays (`T[]`/`Array<T>`),
/// and same-head generic refs (`Wrapper<T>` ↔ `Wrapper<Concrete>`).
fn unify(
    params: &HashSet<String>,
    pattern: &TsType,
    concrete: &TsType,
    concrete_file: &Path,
    env: &mut TypeEnv,
) -> bool {
    if is_wildcard(pattern) {
        return true;
    }
    // Arrays on both sides → recurse on the element type.
    if let (Some(pe), Some(ce)) = (array_elem(pattern), array_elem(concrete)) {
        return unify(params, pe, ce, concrete_file, env);
    }

    let TsType::TsTypeRef(pr) = pattern else {
        return false;
    };
    let Some(pname) = ref_ident(&pr.type_name) else {
        return false;
    };

    // Bare reference to a generic parameter → bind it to the concrete type.
    if pr.type_params.is_none() && params.contains(&pname) {
        env.insert(
            pname,
            TypeBinding {
                origin_file: concrete_file.to_path_buf(),
                ty: concrete.clone(),
                resolved: None,
                admits_undefined: None,
                awaited_admits_undefined: None,
                scope: None,
            },
        );
        return true;
    }

    // Same-head generic reference → recurse positionally over type arguments.
    let TsType::TsTypeRef(cr) = concrete else {
        return false;
    };
    let Some(cname) = ref_ident(&cr.type_name) else {
        return false;
    };
    if cname != pname {
        return false;
    }
    match (&pr.type_params, &cr.type_params) {
        (Some(pa), Some(ca)) if pa.params.len() == ca.params.len() => pa
            .params
            .iter()
            .zip(ca.params.iter())
            .all(|(p, c)| unify(params, p, c, concrete_file, env)),
        (None, None) => true,
        _ => false,
    }
}

/// `unknown` or `any`, which accept every incoming type.
fn is_wildcard(ty: &TsType) -> bool {
    matches!(
        ty,
        TsType::TsKeywordType(k) if matches!(
            k.kind,
            TsKeywordTypeKind::TsUnknownKeyword | TsKeywordTypeKind::TsAnyKeyword
        )
    )
}

/// A bare reference to one of the generic `params` (`T`).
fn is_param(params: &HashSet<String>, ty: &TsType) -> bool {
    matches!(ty, TsType::TsTypeRef(r) if r.type_params.is_none()
        && ref_ident(&r.type_name).is_some_and(|n| params.contains(&n)))
}

/// Whether `ty` refers to any of the generic `params`, at any depth.
fn mentions_any(ty: &TsType, params: &HashSet<String>) -> bool {
    struct Finder<'p> {
        params: &'p HashSet<String>,
        found: bool,
    }
    impl Visit for Finder<'_> {
        fn visit_ts_type_ref(&mut self, r: &swc_ecma_ast::TsTypeRef) {
            if ref_ident(&r.type_name).is_some_and(|n| self.params.contains(&n)) {
                self.found = true;
            }
            r.visit_children_with(self);
        }
    }
    let mut finder = Finder {
        params,
        found: false,
    };
    ty.visit_with(&mut finder);
    finder.found
}

/// The element type of an array type, accepting both `T[]` and `Array<T>` forms.
fn array_elem(ty: &TsType) -> Option<&TsType> {
    match ty {
        TsType::TsArrayType(TsArrayType { elem_type, .. }) => Some(elem_type.as_ref()),
        TsType::TsTypeRef(r) => {
            let name = ref_ident(&r.type_name)?;
            if name == "Array" || name == "ReadonlyArray" {
                r.type_params.as_ref()?.params.first().map(|b| b.as_ref())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The identifier of a simple (non-qualified) type-entity name.
fn ref_ident(name: &TsEntityName) -> Option<String> {
    match name {
        TsEntityName::Ident(i) => Some(i.sym.to_string()),
        TsEntityName::TsQualifiedName(_) => None,
    }
}

#[cfg(test)]
mod tests;
