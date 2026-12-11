//! Instantiation of generic declarations with their type arguments.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;
use swc_ecma_ast::TsType;

use crate::symbols::Symbol;

use super::names::{ref_value, sanitize_name};
use super::union::{is_never_schema, wire_schema};
use super::{InstantiationKey, SchemaCtx, TypeBinding, TypeEnv};

/// How deep one declaration may be re-instantiated with *fresh* arguments
/// before the expansion is folded back onto the instance already in flight.
/// A type that refers to itself with different arguments is not recursive and
/// must be lowered on its own — `Pair<A>` holding `other: Pair<string>` — but a
/// polymorphically recursive one (`Nest<T>` holding `Nest<Nest<T>>`) produces a
/// fresh binding at every level and would never stop. Real DTOs nest a handful
/// of levels at most, so the bound only ever bites on the pathological case.
const MAX_INSTANTIATION_DEPTH: usize = 4;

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

impl<'a> SchemaCtx<'a> {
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
    pub(super) fn instantiate_generic(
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
