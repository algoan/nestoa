//! The OpenAPI operation object of one route.

use serde_json::{Map, Value, json};

use crate::config::Security;

use super::document::bodiless;
use super::{AuthRequirement, ParamLocation, RequestBody, Route, RouteParam};

/// The operation object of the route `r`.
pub(super) fn operation(
    r: &Route,
    error_ref: &Value,
    security: Option<&Security>,
) -> Map<String, Value> {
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
    if !r.parameters.is_empty() {
        op.insert("parameters".into(), parameters(&r.parameters));
    }
    if let Some(body) = &r.request_body {
        op.insert("requestBody".into(), request_body(body));
    }
    op.insert("responses".into(), responses(r, error_ref));
    if let Some(scheme) = security {
        op.insert("security".into(), security_requirements(scheme, r.security));
    }
    op
}

fn parameters(parameters: &[RouteParam]) -> Value {
    let arr: Vec<Value> = parameters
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
    Value::Array(arr)
}

fn request_body(body: &RequestBody) -> Value {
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
    Value::Object(rb)
}

/// The success response of the route `r`, then its error responses.
fn responses(r: &Route, error_ref: &Value) -> Value {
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
    Value::Object(responses)
}

fn security_requirements(scheme: &Security, security: AuthRequirement) -> Value {
    let requirement = json!({ scheme.name.clone(): [] });
    // An empty requirement lets the request go without credentials; an
    // empty list says outright that the operation is public.
    match security {
        AuthRequirement::None => json!([]),
        AuthRequirement::Required => json!([requirement]),
        AuthRequirement::Optional => json!([{}, requirement]),
    }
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
