use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use serde_json::{Map, Value};
use swc_ecma_ast::TsType;

use crate::symbols::Project;

mod class;
mod edit;
mod generics;
mod keyof;
mod lower;
mod names;
mod optional;
mod type_ref;
mod union;
mod validators;

use edit::{ObjectEdit, flatten_object, reshape};
pub(crate) use names::number_json;
pub use names::{decorator_name, describe};
pub(crate) use union::{is_never_schema, wire_schema};

/// Mutable container for the components/schemas section of the OpenAPI doc.
#[derive(Default)]
pub struct ComponentSchemas {
    pub schemas: IndexMap<String, Value>,
    /// Declaration identity (origin file + type name) -> the component name it
    /// was assigned. The same declaration always maps to one component, so a
    /// type referenced from many places is emitted once; a self-reference
    /// hit during lowering finds the in-progress assignment here, which is how
    /// recursive types terminate.
    by_decl: HashMap<(std::path::PathBuf, String), String>,
    /// Declarations lowered in place rather than named, an alias of `void`,
    /// `undefined` or `never`, with their schema: a chain of such aliases
    /// referring to each other more than once is lowered once per alias.
    inlined: HashMap<(std::path::PathBuf, String), Value>,
    /// The same for the instantiations lowered in place (`Identity<void>`).
    inlined_instances: HashMap<InstantiationKey, Value>,
    /// The component names something referred back to while they were
    /// lowered, which have to be registered whatever their schema.
    referred_back: HashSet<String>,
    /// Base (sanitized type) name -> the component names registered under it,
    /// in registration order. Used to detect a same-name collision and to
    /// dedupe a later declaration whose lowered schema is structurally equal to
    /// an earlier sibling.
    by_base: HashMap<String, Vec<String>>,
    /// Every component name currently in use (reserved while lowering, or
    /// committed). Guards against handing out a name that is already taken.
    allocated: HashSet<String>,
    /// Recursive instantiations already lowered, keyed by declaration + the
    /// arguments bound to it. Lives here rather than on `SchemaCtx` because a
    /// context is built per interceptor rewrite: without it, a second route
    /// instantiating `TreeNode<Project>` would lower a duplicate component
    /// under a fresh name instead of reusing the first.
    instantiated: HashMap<InstantiationKey, String>,
    /// The instantiation components something referred back to while they
    /// were lowered. Interceptor output reuses only these: any other
    /// instantiation is inlined there.
    recursive: HashSet<String>,
    /// The defaults being lowered, keyed by declaration, parameter index and
    /// the signature of the arguments bound before it, with the component
    /// name a reference back to that instance reserved. A reference reaching
    /// one of them again (`Link<T, U = Node<T>>`, `Node<T>` holding
    /// `Link<T>`; `A<T = B>`, `B<U = A>`) is the instance in flight.
    defaulting: HashMap<(std::path::PathBuf, String, usize, String), Option<String>>,
    /// The bindings of a reference leaving parameters to their defaults, keyed
    /// by the declaration and the arguments it supplies, so a reference
    /// reached again skips lowering the defaults (which may reach further
    /// defaulted references, exponentially). Keyed by `inline_generics` too,
    /// which decides what the bindings hold.
    by_supplied: HashMap<(bool, InstantiationKey), TypeEnv>,
    /// Property-set edits whose operand was still being lowered: the
    /// component name reserved for the result, the operand, and the edit.
    deferred: Vec<(String, Value, ObjectEdit)>,
    /// The reference to the project type `errorResponses.schema` names, which
    /// every error response uses in place of the built-in body.
    pub error_body: Option<Value>,
}

impl ComponentSchemas {
    /// Apply the property-set edits deferred while their operand was being
    /// lowered, now that every component is complete. One deferred edit may
    /// operate on another's result, so this repeats until nothing changes;
    /// an operand that still cannot be flattened is emitted unchanged.
    pub fn resolve_deferred(&mut self) {
        let mut pending = std::mem::take(&mut self.deferred);
        loop {
            let before = pending.len();
            pending.retain(
                |(name, base, edit)| match reshape(&self.schemas, base, edit) {
                    Some(edited) => {
                        self.schemas.insert(name.clone(), edited);
                        false
                    }
                    None => true,
                },
            );
            if pending.len() == before {
                break;
            }
        }
        for (name, base, _) in pending {
            self.schemas.insert(name, base);
        }
    }

    /// An object-shaped `schema` as one object, its references and `allOf`
    /// branches merged.
    pub fn flatten(&self, schema: &Value) -> Option<Map<String, Value>> {
        flatten_object(&self.schemas, schema, 0)
    }

    /// The schema of property `key` of an object-shaped `schema`.
    pub fn property(&self, schema: &Value, key: &str) -> Option<Value> {
        flatten_object(&self.schemas, schema, 0)?
            .get("properties")?
            .get(key)
            .cloned()
    }

    /// The name of a component `schema` references, directly or through an
    /// `allOf` branch, that is reserved but not yet lowered.
    fn pending_ref(&self, schema: &Value) -> Option<String> {
        if let Some(name) = schema
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|r| r.strip_prefix("#/components/schemas/"))
        {
            let pending = self.allocated.contains(name) && !self.schemas.contains_key(name);
            return pending.then(|| name.to_string());
        }
        schema
            .get("allOf")?
            .as_array()?
            .iter()
            .find_map(|branch| self.pending_ref(branch))
    }

    /// Seed a schema under an exact name (used by tests). Production code goes
    /// through `SchemaCtx::component_ref`, which handles naming and dedup.
    #[cfg(test)]
    pub fn insert(&mut self, name: &str, schema: Value) {
        if !self.schemas.contains_key(name) {
            self.schemas.insert(name.to_string(), schema);
        }
    }

    /// Pick an unused component name for a colliding declaration: prefer
    /// `<owner><base>` (the parent-type prefix), falling back to a numeric
    /// suffix if that is somehow taken too.
    fn fresh_name(&self, owner_prefix: &str, base: &str) -> String {
        let candidate = if owner_prefix.is_empty() {
            base.to_string()
        } else {
            format!("{owner_prefix}{base}")
        };
        if !self.allocated.contains(&candidate) {
            return candidate;
        }
        let mut n = 2;
        loop {
            let c = format!("{candidate}{n}");
            if !self.allocated.contains(&c) {
                return c;
            }
            n += 1;
        }
    }
}

/// A generic type parameter bound to a concrete type, carrying the file the
/// concrete type came from so nested references in it resolve in the right
/// scope. Populated by interceptor unification (see `interceptors.rs`).
#[derive(Clone)]
pub struct TypeBinding {
    pub origin_file: std::path::PathBuf,
    pub ty: TsType,
    /// A pre-lowered schema for this parameter. When set, a reference to the
    /// parameter emits this value verbatim instead of re-lowering `ty`. Used by
    /// generic instantiation (`instantiate_generic`), where an argument such as
    /// `Omit<T, ...>` is lowered under the *outer* env before it shadows the
    /// parameter it binds, so the resolved shape is captured eagerly.
    pub resolved: Option<Value>,
    /// Whether the bound type admits `undefined`, decided where the argument
    /// was written. Set alongside `resolved`, whose schema drops `undefined`.
    pub admits_undefined: Option<bool>,
    /// Whether `Awaited<>` of the bound type admits `undefined`, decided
    /// where the argument was written, like `admits_undefined`.
    pub awaited_admits_undefined: Option<bool>,
    /// The bindings `ty` was written under, which decide the two flags above
    /// when they are unset.
    pub scope: Option<std::rc::Rc<TypeEnv>>,
}

/// Map of type-parameter name -> bound concrete type.
pub type TypeEnv = HashMap<String, TypeBinding>;

/// Identity of one generic instantiation: the declaration it expands, plus the
/// lowered shapes bound to its parameters. Two references to the same generic
/// with different arguments are different instantiations.
pub type InstantiationKey = (std::path::PathBuf, String, String);

pub struct SchemaCtx<'a> {
    pub project: &'a Project,
    pub components: &'a mut ComponentSchemas,
    /// Active generic substitutions: an interceptor's bindings, or those of
    /// the generic instantiation being lowered. Owned so it can be temporarily
    /// replaced when instantiating a nested generic type (whose own parameters
    /// shadow the outer ones).
    pub type_env: Option<TypeEnv>,
    /// Inline generic instantiations instead of registering one component per
    /// instantiation. Set by interceptor rewrites, whose output is per route.
    pub inline_generics: bool,
    /// User-configured transparent wrapper types (`Config::passthrough_types`),
    /// each lowered to its first type argument. Extends the built-in passthrough
    /// set (`Promise`, `Observable`, `Partial`, …).
    pub passthrough_types: &'a [String],
    /// Component name of the type whose body is currently being lowered. A
    /// same-named child encountered here is disambiguated by prefixing this
    /// owner's name (`Party` + `Identity` -> `PartyIdentity`). `None` at the
    /// top level (route bodies/responses), so the first type keeps its bare name.
    pub current_owner: Option<String>,
    /// The instantiations `instantiate_generic` is currently lowering, outermost
    /// first: the identity, the component name to build if it is ever referred
    /// back to, and that name once allocated. Allocating lazily keeps a
    /// declaration that never refers to itself inlined whole. Arguments are
    /// lowered before an entry is pushed, so a finite nesting (`Box<Box<T>>`)
    /// completes and pops before the outer level pushes, and is never mistaken
    /// for recursion.
    pub instantiating: Vec<(InstantiationKey, String, Option<String>)>,
}

#[cfg(test)]
mod tests;
