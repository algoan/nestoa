//! The OpenAPI document assembled from the extracted routes.

use std::path::Path;

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use swc_ecma_ast::Class;

use crate::config::{Config, ErrorSchema, OpenApiVersion};
use crate::dialect::{self, is_instance_data, is_name_keyed_map};
use crate::errors;
use crate::schema::ComponentSchemas;

use super::paths::{anonymous_class_name, warn_param_name_conflicts};
use super::{AuthRequirement, HttpMethod, ParamLocation, Route};

/// Convert routes + components into an OpenAPI document, in the version
/// `config.openapi_version` selects (3.1 natively; 3.0.3 via `dialect`).
pub fn to_openapi(config: &Config, routes: &[Route], mut components: ComponentSchemas) -> Value {
    components.resolve_deferred();
    // Every error response references one body: the project type
    // `errorResponses.schema` names, or a schema registered once, if any route
    // emits an error response, under a name no project schema takes.
    // Tree-shaking below drops it if nothing ends up referencing it.
    let error_ref = match components.error_body.take() {
        Some(body) => body,
        None => {
            let name = errors::error_schema_name(|n| components.schemas.contains_key(n));
            if routes.iter().any(|r| !r.errors.is_empty()) {
                let schema = match &config.error_responses.schema {
                    Some(ErrorSchema::Inline(schema)) => Value::Object(schema.clone()),
                    _ => errors::error_schema(),
                };
                components.schemas.insert(name.clone(), schema);
            }
            json!({ "$ref": format!("#/components/schemas/{name}") })
        }
    };
    let security = config.security.enabled.then_some(&config.security);
    let mut secured = false;
    let mut paths: IndexMap<String, Map<String, Value>> = IndexMap::new();
    // NestJS registers handlers in declaration order and the router serves the
    // first match, so an `@All` and an explicit verb on the same method and path
    // resolve to whichever came first. Two explicit handlers keep last-wins, with
    // a warning naming both.
    let mut catch_all_slots: std::collections::HashSet<(&str, HttpMethod)> =
        std::collections::HashSet::new();
    let mut handlers: std::collections::HashMap<(&str, HttpMethod), &Route> =
        std::collections::HashMap::new();
    for r in routes {
        let slot = (r.path.as_str(), r.method);
        let taken = paths
            .get(&r.path)
            .is_some_and(|ops| ops.contains_key(r.method.as_lower()));
        if catch_all_slots.contains(&slot) || (r.catch_all && taken) {
            continue;
        }
        if r.catch_all {
            catch_all_slots.insert(slot);
        }
        if let Some(previous) = handlers.insert(slot, r)
            && (previous.file != r.file || previous.handler != r.handler)
        {
            let (overriding, overridden) = if previous.handler == r.handler {
                (
                    format!("{} ({})", r.handler, r.file.display()),
                    format!("{} ({})", previous.handler, previous.file.display()),
                )
            } else {
                (r.handler.clone(), previous.handler.clone())
            };
            crate::diag::warn(format!(
                "{} {}: {overriding} overrides {overridden}",
                r.method.as_lower().to_uppercase(),
                r.path,
            ));
        }
        let entry = paths.entry(r.path.clone()).or_default();
        let mut op = Map::new();
        if let Some(s) = &r.summary {
            op.insert("summary".into(), Value::String(s.clone()));
        }
        if let Some(d) = &r.description {
            op.insert("description".into(), Value::String(d.clone()));
        }
        // Made unique once the paths are sorted.
        op.insert(
            "operationId".into(),
            Value::String(r.handler.replace('.', "_")),
        );
        if r.deprecated {
            op.insert("deprecated".into(), Value::Bool(true));
        }
        if !r.tags.is_empty() {
            op.insert(
                "tags".into(),
                Value::Array(r.tags.iter().cloned().map(Value::String).collect()),
            );
        }
        // Parameters
        if !r.parameters.is_empty() {
            let arr: Vec<Value> = r
                .parameters
                .iter()
                .map(|p| {
                    let mut m = Map::new();
                    m.insert("name".into(), Value::String(p.name.clone()));
                    m.insert(
                        "in".into(),
                        Value::String(
                            match p.location {
                                ParamLocation::Path => "path",
                                ParamLocation::Query => "query",
                                ParamLocation::Header => "header",
                            }
                            .into(),
                        ),
                    );
                    m.insert("required".into(), Value::Bool(p.required));
                    if let Some(d) = &p.description {
                        m.insert("description".into(), Value::String(d.clone()));
                    }
                    m.insert("schema".into(), p.schema.clone());
                    Value::Object(m)
                })
                .collect();
            op.insert("parameters".into(), Value::Array(arr));
        }
        // Request body
        if let Some(body) = &r.request_body {
            let mut content = Map::new();
            let mut media = Map::new();
            media.insert("schema".into(), body.schema.clone());
            content.insert(body.media_type.into(), Value::Object(media));
            let mut rb = Map::new();
            rb.insert("required".into(), Value::Bool(body.required));
            if let Some(d) = &body.description {
                rb.insert("description".into(), Value::String(d.clone()));
            }
            rb.insert("content".into(), Value::Object(content));
            op.insert("requestBody".into(), Value::Object(rb));
        }
        // Responses
        let mut responses = Map::new();
        let mut status = Map::new();
        status.insert(
            "description".into(),
            Value::String(default_status_text(r.status_code).to_string()),
        );
        if r.redirect {
            status.insert(
                "headers".into(),
                json!({ "Location": { "description": "The redirect target", "schema": { "type": "string" } } }),
            );
        }
        if let Some(schema) = r.response.as_ref().filter(|_| !bodiless(r.status_code)) {
            let mut content = Map::new();
            let mut media = Map::new();
            media.insert("schema".into(), schema.clone());
            content.insert(r.response_media_type.clone(), Value::Object(media));
            status.insert("content".into(), Value::Object(content));
        }
        responses.insert(r.status_code.to_string(), Value::Object(status));
        // Error responses: each references the shared `Error` component so the
        // body shape is documented once. A code that somehow coincides with the
        // success status never overwrites it (the success entry was inserted
        // first and `entry` is a no-op then).
        for (code, description) in &r.errors {
            if *code == r.status_code {
                continue;
            }
            let mut status = Map::new();
            status.insert("description".into(), Value::String(description.clone()));
            let mut content = Map::new();
            let mut media = Map::new();
            media.insert("schema".into(), error_ref.clone());
            content.insert("application/json".into(), Value::Object(media));
            status.insert("content".into(), Value::Object(content));
            responses.insert(code.to_string(), Value::Object(status));
        }
        op.insert("responses".into(), Value::Object(responses));
        if let Some(scheme) = security {
            let requirement = json!({ scheme.name.clone(): [] });
            // An empty requirement lets the request go without credentials; an
            // empty list says outright that the operation is public.
            let requirements = match r.security {
                AuthRequirement::None => json!([]),
                AuthRequirement::Required => json!([requirement]),
                AuthRequirement::Optional => json!([{}, requirement]),
            };
            secured |= r.security != AuthRequirement::None;
            op.insert("security".into(), requirements);
        }
        entry.insert(r.method.as_lower().to_string(), Value::Object(op));
    }

    warn_param_name_conflicts(paths.keys());

    // Sort paths, and the HTTP methods within each path, alphabetically. Routes
    // are collected in source/file order, so without this the output would drift
    // when the codebase is refactored (files moved, controllers reordered) even
    // though the API itself is unchanged. Sorting keeps the document idempotent.
    let mut sorted_paths: Vec<(String, Map<String, Value>)> = paths.into_iter().collect();
    sorted_paths.sort_by(|a, b| a.0.cmp(&b.0));

    let mut paths_json: Map<String, Value> = Map::new();
    let mut operation_ids = std::collections::HashSet::new();
    for (p, ops) in sorted_paths {
        let mut sorted_ops: Vec<(String, Value)> = ops.into_iter().collect();
        sorted_ops.sort_by(|a, b| a.0.cmp(&b.0));
        // A handler serving several paths or methods numbers its later
        // operations, in document order.
        for (_, op) in &mut sorted_ops {
            let base = op["operationId"].as_str().unwrap_or_default().to_string();
            let mut id = base.clone();
            let mut n = 1;
            while !operation_ids.insert(id.clone()) {
                n += 1;
                id = format!("{base}_{n}");
            }
            op["operationId"] = Value::String(id);
        }
        paths_json.insert(p, Value::Object(sorted_ops.into_iter().collect()));
    }

    let mut info = Map::new();
    info.insert("title".into(), Value::String(config.info.title.clone()));
    info.insert("version".into(), Value::String(config.info.version.clone()));
    if let Some(d) = &config.info.description {
        info.insert("description".into(), Value::String(d.clone()));
    }

    // Tree-shake the component schemas: keep only those reachable from the
    // paths via `$ref`, following references transitively through other
    // schemas. Types are collected eagerly while lowering (a DTO may pull in
    // helper types that no route ultimately returns, or an interceptor may
    // replace a declared return type), so without this the document accumulates
    // orphaned schemas that bloat the output and confuse consumers.
    let reachable = reachable_schemas(&paths_json, &components.schemas);

    let mut root = Map::new();
    root.insert(
        "openapi".into(),
        Value::String(config.openapi_version.as_str().into()),
    );
    root.insert("info".into(), Value::Object(info));
    root.insert("paths".into(), Value::Object(paths_json));
    // Schemas are collected in type-encounter order, which also follows file
    // order; sort them for the same refactor-stability reason as paths.
    let mut schema_pairs: Vec<(String, Value)> = components
        .schemas
        .into_iter()
        .filter(|(name, _)| reachable.contains(name))
        .collect();
    let mut comp = Map::new();
    if !schema_pairs.is_empty() {
        schema_pairs.sort_by(|a, b| a.0.cmp(&b.0));
        let schemas: Map<String, Value> = schema_pairs.into_iter().collect();
        comp.insert("schemas".into(), Value::Object(schemas));
    }
    if let Some(scheme) = security.filter(|_| secured) {
        comp.insert(
            "securitySchemes".into(),
            json!({ scheme.name.clone(): scheme.scheme.clone() }),
        );
    }
    if !comp.is_empty() {
        root.insert("components".into(), Value::Object(comp));
    }
    let mut doc = Value::Object(root);
    if config.openapi_version == OpenApiVersion::V30 {
        dialect::downgrade_to_30(&mut doc);
    }
    doc
}

/// Component-schema name referenced by a `$ref` of the form
/// `#/components/schemas/<name>`, if it matches that shape.
fn ref_target(value: &Value) -> Option<&str> {
    value
        .as_str()
        .and_then(|s| s.strip_prefix("#/components/schemas/"))
}

/// The classes a module declares at its top level, exported or not, with their
/// names (a default-exported anonymous class is named after its file).
pub(crate) fn module_classes<'m>(
    file: &Path,
    module: &'m swc_ecma_ast::Module,
) -> Vec<(String, &'m Class)> {
    use swc_ecma_ast::{Decl, DefaultDecl, ModuleDecl, ModuleItem, Stmt};
    module
        .body
        .iter()
        .filter_map(|item| match item {
            ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(e)) => match &e.decl {
                Decl::Class(c) => Some((c.ident.sym.to_string(), &*c.class)),
                _ => None,
            },
            ModuleItem::Stmt(Stmt::Decl(Decl::Class(c))) => {
                Some((c.ident.sym.to_string(), &*c.class))
            }
            ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(e)) => match &e.decl {
                DefaultDecl::Class(c) => Some((
                    c.ident
                        .as_ref()
                        .map_or_else(|| anonymous_class_name(file), |i| i.sym.to_string()),
                    &*c.class,
                )),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Collect every component-schema name referenced by a `$ref` anywhere within
/// `value` (recursing through objects and arrays). An `example` and other
/// instance data are skipped, as in `dialect`: a `$ref` there is data.
fn collect_refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                if key == "$ref" {
                    if let Some(name) = ref_target(v) {
                        out.push(name.to_string());
                    }
                } else if is_name_keyed_map(key)
                    && let Value::Object(entries) = v
                {
                    entries.values().for_each(|entry| collect_refs(entry, out));
                } else if !is_instance_data(key) {
                    collect_refs(v, out);
                }
            }
        }
        Value::Array(items) => {
            for v in items {
                collect_refs(v, out);
            }
        }
        _ => {}
    }
}

/// Compute the set of component schemas reachable from the paths: start with
/// every `$ref` used by an operation, then transitively follow `$ref`s found
/// inside the referenced schemas. A missing target (dangling `$ref`) is simply
/// skipped — tree-shaking never invents schemas.
pub(crate) fn reachable_schemas(
    paths: &Map<String, Value>,
    schemas: &IndexMap<String, Value>,
) -> std::collections::HashSet<String> {
    let mut reachable = std::collections::HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    for item in paths.values() {
        collect_refs(item, &mut queue);
    }

    while let Some(name) = queue.pop() {
        if !reachable.insert(name.clone()) {
            continue;
        }
        if let Some(schema) = schemas.get(&name) {
            collect_refs(schema, &mut queue);
        }
    }
    reachable
}

/// Statuses whose response never carries a body.
pub(super) fn bodiless(code: u16) -> bool {
    matches!(code, 204 | 205 | 304)
}

fn default_status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        _ => "Response",
    }
}
