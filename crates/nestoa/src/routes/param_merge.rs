//! How pipes, defaults and repeated reads shape the parameters of a route.

use serde_json::{Value, json};
use swc_ecma_ast::{Decorator, Expr};

use crate::schema::ComponentSchemas;

use super::{ParamLocation, RouteParam};

/// What a parameter's pipes (`@Query('page', new DefaultValuePipe(1),
/// ParseIntPipe)`) say about it.
#[derive(Default)]
pub(super) struct PipeEffects {
    /// The wire type a parse pipe accepts, replacing the declared type.
    pub(super) schema: Option<Value>,
    /// `DefaultValuePipe`'s value.
    pub(super) default: Option<Value>,
    /// Whether the pipes decide that the parameter must be sent: `false`
    /// when a missing value reaches a default (or only optional parse
    /// pipes), `true` when a parse pipe rejects it first. `None` leaves it
    /// to the parameter's `?`.
    pub(super) required: Option<bool>,
}

/// Pipes run in order, so a missing value is only safe if it reaches a
/// `DefaultValuePipe` without first meeting a parse pipe that rejects it.
/// `named`: the first argument is the parameter's name, not a pipe.
pub(super) fn pipe_effects(
    d: &Decorator,
    named: bool,
    pipe_name: impl Fn(&Expr) -> Option<String>,
    default_value: impl Fn(&Expr) -> Option<Value>,
    optional_option: impl Fn(&Expr) -> bool,
) -> PipeEffects {
    let mut effects = PipeEffects::default();
    let Expr::Call(call) = &*d.expr else {
        return effects;
    };
    let mut optional_parser = false;
    // The parse pipes a missing value goes through after its default.
    let mut after_default: Vec<Value> = Vec::new();
    let mut default_seen = false;
    for arg in call.args.iter().skip(usize::from(named)) {
        // `ParseIntPipe`, `new ParseIntPipe(...)`, or through a namespace
        // (`Common.ParseIntPipe`).
        let (class, args) = match arg.expr.as_ref() {
            Expr::New(n) => (&*n.callee, n.args.as_deref().unwrap_or_default()),
            e => (e, &[][..]),
        };
        let Some(name) = pipe_name(class) else {
            continue;
        };
        let name = name.as_str();
        let schema = match name {
            // A missing value gets the default from here on, whether or not
            // it can be written down.
            "DefaultValuePipe" => {
                if effects.required.is_none() {
                    effects.default = args.first().and_then(|a| default_value(&a.expr));
                    effects.required = Some(false);
                    default_seen = true;
                }
                continue;
            }
            "ParseIntPipe" => json!({ "type": "integer" }),
            "ParseFloatPipe" => json!({ "type": "number" }),
            "ParseBoolPipe" => json!({ "type": "boolean" }),
            "ParseUUIDPipe" => json!({ "type": "string", "format": "uuid" }),
            _ => continue,
        };
        if default_seen {
            after_default.push(schema.clone());
        }
        effects.schema = Some(schema);
        let optional = args.first().is_some_and(|a| optional_option(&a.expr));
        if optional {
            optional_parser = true;
        } else if effects.required.is_none() {
            effects.required = Some(true);
        }
    }
    if optional_parser && effects.required.is_none() {
        effects.required = Some(false);
    }
    // A default that can't be read may be rejected by the parse pipes after
    // it: then only the parameter's `?` can tell.
    if default_seen && effects.default.is_none() && !after_default.is_empty() {
        effects.required = None;
    }
    // The default goes through the parse pipes after it; one inserted after
    // every parse pipe is documented only if it already has the wire type.
    if let Some(default) = effects.default.take() {
        effects.default = match (&effects.schema, after_default.is_empty()) {
            (Some(schema), true) => {
                parsed_default(default.clone(), schema).filter(|parsed| *parsed == default)
            }
            _ => {
                let parsed = after_default.iter().try_fold(default, parsed_default);
                // A pipe after the default rejects it: a missing value fails.
                if parsed.is_none() {
                    effects.required = Some(true);
                }
                parsed
            }
        };
    }
    effects
}

/// `default` as a value of the type a parse pipe produces, if it converts.
fn parsed_default(default: Value, schema: &Value) -> Option<Value> {
    let text = match &default {
        Value::String(s) => s.trim().to_string(),
        other => other.to_string(),
    };
    match schema["type"].as_str()? {
        "integer" => text.parse::<i64>().ok().map(Value::from),
        // `NaN` and `Infinity` parse, but the pipe rejects them.
        "number" => text
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(crate::schema::number_json),
        "boolean" => match text.as_str() {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        _ => default.as_str().map(|s| Value::String(s.to_string())),
    }
}

/// A schema's `type`, following a `$ref` (`page?: PageText`, an alias of
/// `string`).
fn schema_type<'a>(schema: &'a Value, components: &'a ComponentSchemas) -> Option<&'a str> {
    match schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
    {
        Some(name) => schema_type(components.schemas.get(name)?, components),
        None => schema["type"].as_str(),
    }
}

/// Whether two parameters of one location have the same name; header names
/// are case-insensitive.
/// Adds a parameter to a route's. `@Query('a')` twice reads one parameter,
/// which OpenAPI allows once per location: it must satisfy both.
pub(super) fn add_param(
    params: &mut Vec<RouteParam>,
    rp: RouteParam,
    components: &ComponentSchemas,
) {
    match params
        .iter_mut()
        .find(|p| p.location == rp.location && same_name(p, &rp))
    {
        Some(p) => {
            p.required |= rp.required;
            p.schema = merged_param_schema(p.schema.take(), rp.schema, components);
            p.description = p.description.take().or(rp.description);
        }
        None => params.push(rp),
    }
}

fn same_name(a: &RouteParam, b: &RouteParam) -> bool {
    match a.location {
        ParamLocation::Header => a.name.eq_ignore_ascii_case(&b.name),
        _ => a.name == b.name,
    }
}

/// The schema of a parameter two declarations read. Both must hold, except
/// that a `string` gives way to another type: the wire value is a string
/// either way, and the other type is what a parse pipe turns it into.
fn merged_param_schema(first: Value, second: Value, components: &ComponentSchemas) -> Value {
    if first == second {
        return first;
    }
    match (
        schema_type(&first, components),
        schema_type(&second, components),
    ) {
        (Some("string"), Some(b)) if b != "string" => second,
        (Some(a), Some("string")) if a != "string" => first,
        _ => json!({ "allOf": [first, second] }),
    }
}

/// Headers OpenAPI ignores when declared as parameters: they are described
/// by the operation's security and media types instead.
pub(super) const IGNORED_HEADERS: [&str; 3] = ["Accept", "Content-Type", "Authorization"];

/// `schema` without its `description`.
fn undocumented(schema: &Value) -> Value {
    let mut schema = schema.clone();
    if let Some(o) = schema.as_object_mut() {
        o.remove("description");
    }
    schema
}

/// An object schema's properties, and the names of the required ones.
type ObjectMembers = (Vec<(String, Value)>, Vec<String>);

/// The properties of an object schema, following `$ref`s into `components`
/// and merging `allOf` branches, with the names of the required ones.
/// `None` when the schema isn't such an object.
pub(super) fn object_members(
    schema: &Value,
    components: &ComponentSchemas,
) -> Option<ObjectMembers> {
    if let Some(name) = schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
    {
        return object_members(components.schemas.get(name)?, components);
    }
    // A property declared in several branches (a field a subclass
    // redeclares) must satisfy each declaration.
    if let Some(branches) = schema.get("allOf").and_then(Value::as_array) {
        let (mut properties, mut required): ObjectMembers = (Vec::new(), Vec::new());
        for branch in branches {
            let (p, r) = object_members(branch, components)?;
            for (name, schema) in p {
                match properties.iter_mut().find(|(n, _)| *n == name) {
                    // Only the documentation differs: the subclass's wins.
                    Some((_, existing)) if undocumented(existing) == undocumented(&schema) => {
                        *existing = schema;
                    }
                    Some((_, existing)) => {
                        *existing = json!({ "allOf": [existing.take(), schema] });
                    }
                    None => properties.push((name, schema)),
                }
            }
            for name in r {
                if !required.contains(&name) {
                    required.push(name);
                }
            }
        }
        return Some((properties, required));
    }
    let properties = schema.get("properties")?.as_object()?;
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| {
            r.iter()
                .filter_map(|n| n.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Some((
        properties
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        required,
    ))
}
