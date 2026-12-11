//! Lowering of type references: built-in wrappers, utility types and named declarations.

use std::path::Path;

use serde_json::{Map, Value, json};
use swc_ecma_ast::{TsEntityName, TsType, TsTypeParamInstantiation, TsTypeRef};

use crate::symbols::{Symbol, enum_member_values};

use super::SchemaCtx;
use super::edit::ObjectEdit;
use super::names::{entity_name, enum_value_json, enum_value_type, ref_value, sanitize_name};
use super::union::{filter_union, is_never_schema, strip_null, wire_schema};

impl<'a> SchemaCtx<'a> {
    pub(super) fn type_ref_schema(&mut self, file: &Path, r: &TsTypeRef) -> Value {
        // Qualified name like `FileState.OK` — resolve to the literal value of the enum member.
        if let TsEntityName::TsQualifiedName(q) = &r.type_name {
            let parent = entity_name(&q.left);
            let member = q.right.sym.to_string();
            if let Some((_, Symbol::Enum(e))) = self.project.resolve(file, &parent)
                && let Some((_, value)) = enum_member_values(&e)
                    .into_iter()
                    .find(|(name, _)| *name == member)
            {
                return match value {
                    Some(v) => {
                        json!({ "type": enum_value_type(&v), "enum": [enum_value_json(&v)] })
                    }
                    None => json!({ "x-unresolved": format!("{parent}.{member}") }),
                };
            }
            // Namespace-qualified type, e.g. `Enums.AccountType` where `Enums`
            // is a TS namespace (`import * as Enums` / `export * as Enums`).
            if let Some((decl_file, sym)) = self
                .project
                .resolve_namespace_member(file, &parent, &member)
            {
                return self.declaration_ref(
                    file,
                    &decl_file,
                    &member,
                    &sym,
                    r.type_params.as_deref(),
                );
            }
            // Unknown — fall through and return placeholder.
            return json!({ "x-unresolved": format!("{}.{}", parent, member) });
        }
        let name = entity_name(&r.type_name);
        // Generic substitution: a bare reference to a bound interceptor type
        // parameter (e.g. `T`) lowers to the bound concrete type, resolved in
        // the file that type came from, under the bindings in effect where it
        // was written: none for the handler's type, an earlier interceptor's
        // for a chained one. Never the current env, which would loop on a
        // parameter bound to a type of the same name.
        if r.type_params.is_none()
            && let Some(binding) = self
                .type_env
                .as_ref()
                .and_then(|env| env.get(&name))
                .cloned()
        {
            // Instantiation captured a pre-lowered shape — emit it directly.
            if let Some(resolved) = binding.resolved {
                return resolved;
            }
            let saved = std::mem::replace(&mut self.type_env, binding.scope.as_deref().cloned());
            let schema = self.ts_type_to_schema(&binding.origin_file, &binding.ty);
            self.type_env = saved;
            return schema;
        }
        // User-configured transparent wrappers: lower to the first type argument
        // (a bare reference with no args lowers as the wrapper name itself).
        if self.passthrough_types.iter().any(|t| t == &name)
            && let Some(args) = &r.type_params
            && let Some(first) = args.params.first()
        {
            return self.ts_type_to_schema(file, first);
        }
        // Built-in generic handling. The newer built-ins give way to a project
        // declaration of the same name (`class Set<T>`).
        let shadowed = matches!(
            name.as_str(),
            "Awaited" | "Set" | "ReadonlySet" | "Map" | "ReadonlyMap"
        ) && self.project.resolve(file, &name).is_some();
        match if shadowed { "" } else { name.as_str() } {
            "Promise" | "Observable" | "Awaited" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    return self.ts_type_to_schema(file, first);
                }
                return json!({});
            }
            "Array" | "ReadonlyArray" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    return json!({ "type": "array", "items": self.nested_schema(file, first) });
                }
                return json!({ "type": "array" });
            }
            "Partial" | "Required" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    let base = self.ts_type_to_schema(file, first);
                    let edit = if name == "Partial" {
                        ObjectEdit::AllOptional
                    } else {
                        ObjectEdit::AllRequired
                    };
                    return self.reshape_object(base, &edit);
                }
            }
            "Readonly" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    return self.ts_type_to_schema(file, first);
                }
            }
            "NonNullable" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    let schema = self.ts_type_to_schema(file, first);
                    return strip_null(&self.components.schemas, schema);
                }
            }
            "Set" | "ReadonlySet" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    return json!({
                        "type": "array",
                        "items": self.nested_schema(file, first),
                        "uniqueItems": true,
                    });
                }
            }
            "Map" | "ReadonlyMap" => {
                if let Some(args) = &r.type_params
                    && let Some(value_t) = args.params.get(1)
                {
                    return json!({
                        "type": "object",
                        "additionalProperties": self.nested_schema(file, value_t),
                    });
                }
            }
            "Omit" | "Pick" => {
                if let Some(args) = &r.type_params
                    && let Some(first) = args.params.first()
                {
                    let base = self.ts_type_to_schema(file, first);
                    let Some(keys) = args
                        .params
                        .get(1)
                        .and_then(|k| self.string_union_keys(file, k, 0))
                    else {
                        return json!({ "x-unresolved": format!("{name}<…>") });
                    };
                    let edit = if name == "Omit" {
                        ObjectEdit::Omit(keys)
                    } else {
                        ObjectEdit::Pick(keys)
                    };
                    return self.reshape_object(base, &edit);
                }
            }
            "Exclude" | "Extract" => {
                if let Some(args) = &r.type_params
                    && let [from, filter] = args.params.as_slice()
                {
                    let from = self.ts_type_to_schema(file, from);
                    let filter = self.ts_type_to_schema(file, filter);
                    return filter_union(
                        &self.components.schemas,
                        from,
                        &filter,
                        name == "Extract",
                    )
                    .unwrap_or_else(|| json!({ "x-unresolved": format!("{name}<…>") }));
                }
            }
            "Record" => {
                if let Some(args) = &r.type_params
                    && let [key_t, value_t] = args.params.as_slice()
                {
                    let value = self.nested_schema(file, value_t);
                    if let Some(keys) = self.string_union_keys(file, key_t, 0) {
                        let props: Map<String, Value> =
                            keys.iter().map(|k| (k.clone(), value.clone())).collect();
                        let mut record = json!({ "type": "object", "properties": props });
                        if !self.admits_undefined(file, value_t, 0) {
                            record["required"] = json!(keys);
                        }
                        return record;
                    }
                    return json!({
                        "type": "object",
                        "additionalProperties": value,
                    });
                }
                return json!({ "type": "object" });
            }
            "Date" => return json!({ "type": "string", "format": "date-time" }),
            "ObjectId" | "Buffer" => return json!({ "type": "string" }),
            _ => {}
        }

        // Resolve to a project symbol.
        if let Some((decl_file, sym)) = self.project.resolve(file, &name) {
            return self.declaration_ref(file, &decl_file, &name, &sym, r.type_params.as_deref());
        }
        // Unknown — leave a permissive placeholder annotated with the name.
        json!({ "x-unresolved": name })
    }

    /// Resolve a bare type name (written as it would appear in source, looked
    /// up against `file`'s imports) into a schema, registering it as a reusable
    /// component. An unresolvable name yields an `x-unresolved` placeholder,
    /// exactly as an unresolved `TsTypeRef` would. Used by `@route-mapping`,
    /// where the type is named in JSDoc rather than in the AST.
    pub fn named_type_to_schema(&mut self, file: &Path, type_name: &str) -> Value {
        if let Some((decl_file, sym)) = self.project.resolve(file, type_name) {
            self.declaration_ref(file, &decl_file, type_name, &sym, None)
        } else {
            json!({ "x-unresolved": type_name })
        }
    }

    /// A reference to a project declaration, written in `file` with `args`. A
    /// generic declaration is instantiated with the arguments, its defaults
    /// filling the missing ones; a reference that binds none of its parameters
    /// (no arguments, no defaults) is a plain `component_ref`.
    fn declaration_ref(
        &mut self,
        file: &Path,
        decl_file: &Path,
        type_name: &str,
        sym: &Symbol,
        args: Option<&TsTypeParamInstantiation>,
    ) -> Value {
        let args: Vec<&TsType> = args
            .map(|a| a.params.iter().map(|p| &**p).collect())
            .unwrap_or_default();
        self.instantiate_generic(file, decl_file, type_name, sym, &args)
            .unwrap_or_else(|| self.component_ref(decl_file, type_name, sym))
    }

    /// Resolve a reference to a named project type into a `$ref`, registering
    /// the type as a reusable component on first encounter.
    ///
    /// Naming rules:
    /// - The same declaration (same origin file + type name) is always emitted
    ///   as one component, regardless of how many places reference it.
    /// - The first declaration to claim a given base name keeps it bare.
    /// - A *different* declaration that wants an already-taken base name is
    ///   either deduped against a structurally-equal sibling, or — when its
    ///   shape differs — registered under a fresh name prefixed with the
    ///   enclosing type's name (`Party` + `Identity` -> `PartyIdentity`).
    ///
    /// A declaration is identified by its own name, so references through
    /// different import aliases share one component; it is *named* after the
    /// first reference, keeping an alias chosen to tell same-named declarations
    /// apart (`Account as MastercardAccount`).
    pub(super) fn component_ref(
        &mut self,
        decl_file: &Path,
        type_name: &str,
        sym: &Symbol,
    ) -> Value {
        let key = (decl_file.to_path_buf(), sym.name());
        // Already assigned: a repeat reference, or an in-progress recursion
        // that must resolve to the name reserved below.
        if let Some(schema) = self.components.inlined.get(&key) {
            return schema.clone();
        }
        if let Some(name) = self.components.by_decl.get(&key) {
            if !self.components.schemas.contains_key(name) {
                self.components.referred_back.insert(name.clone());
            }
            return ref_value(name);
        }
        let base = sanitize_name(type_name);
        // First declaration to claim this base keeps it bare; a later, distinct
        // one is disambiguated with its owner's name.
        let provisional = if self.components.allocated.contains(&base) {
            let owner = self
                .current_owner
                .clone()
                .map(|o| sanitize_name(&o))
                .unwrap_or_default();
            self.components.fresh_name(&owner, &base)
        } else {
            base.clone()
        };
        // Reserve and record the assignment *before* lowering, so a self
        // reference inside the body resolves back to this name.
        self.components.allocated.insert(provisional.clone());
        self.components
            .by_decl
            .insert(key.clone(), provisional.clone());
        // Lower with this type as the owner, so a same-named child is prefixed
        // by *this* type's name rather than an outer one.
        // A shared component never depends on where it is first reached: the
        // bindings in scope there belong to the referencing body, and may
        // shadow names the declaration uses (`interface Box<Item>`).
        let saved_owner = self.current_owner.replace(provisional.clone());
        let saved_env = self.type_env.take();
        let saved_inline = std::mem::replace(&mut self.inline_generics, false);
        let schema = self.symbol_to_schema(decl_file, sym);
        self.current_owner = saved_owner;
        self.type_env = saved_env;
        self.inline_generics = saved_inline;
        // An alias of `void`/`undefined` (`type NoContent = void`) or `never`
        // is not named: each reference lowers as the keyword would, so that a
        // union drops it and a response is left out.
        let in_place = schema.is_null() || is_never_schema(&schema);
        if in_place && !self.components.referred_back.contains(&provisional) {
            self.components.allocated.remove(&provisional);
            self.components.by_decl.remove(&key);
            self.components.inlined.insert(key, schema.clone());
            return schema;
        }
        let schema = wire_schema(schema);
        // A collision (provisional != base) may still be a duplicate: reuse an
        // earlier sibling with an identical shape instead of adding a copy.
        // Not one referred back to: those references hold the provisional name.
        if provisional != base
            && !self.components.referred_back.contains(&provisional)
            && let Some(siblings) = self.components.by_base.get(&base).cloned()
        {
            for existing in siblings {
                if self.components.schemas.get(&existing) == Some(&schema) {
                    self.components.allocated.remove(&provisional);
                    self.components.by_decl.insert(key, existing.clone());
                    return ref_value(&existing);
                }
            }
        }
        self.components.schemas.insert(provisional.clone(), schema);
        self.components
            .by_base
            .entry(base)
            .or_default()
            .push(provisional.clone());
        ref_value(&provisional)
    }
}
