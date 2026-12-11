//! The `security` and `errorResponses` config sections.

use serde::{Deserialize, Serialize};

use super::default_true;

/// See `Config::security`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Security {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// The key of the scheme in `components.securitySchemes`.
    #[serde(default = "default_security_name")]
    pub name: String,
    /// The OpenAPI Security Scheme Object, emitted verbatim.
    #[serde(default = "default_security_scheme")]
    pub scheme: serde_json::Value,
}

impl Default for Security {
    fn default() -> Self {
        Self {
            enabled: true,
            name: default_security_name(),
            scheme: default_security_scheme(),
        }
    }
}

fn default_security_name() -> String {
    "bearerAuth".to_string()
}

fn default_security_scheme() -> serde_json::Value {
    serde_json::json!({ "type": "http", "scheme": "bearer" })
}

/// Configuration for automatic error-response generation. Recovers the
/// `400`/`401`/`403`/`404`/`409`/`413`/`422` responses NestJS produces but that
/// never appear in a handler's return type. Every field defaults to a value
/// grounded in common NestJS setups, so an empty `errorResponses`
/// (or none at all) still auto-emits the deterministic set: `401` for guarded
/// routes, `403` for `@Roles`, `400` for validated bodies, and the pipe-mapped
/// `404`/`400`. The map only *tunes* names/scope and *adds* the service-thrown
/// codes a controller signature cannot reveal.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErrorResponses {
    /// Master switch. When false, no error responses are emitted at all.
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// How authentication is wired, which decides where `401` applies:
    /// - `global`: every route is protected (the app registers an `APP_GUARD`
    ///   auth guard). Emit `401` unless the route opts out.
    /// - `per-controller`: only routes whose controller/method carries a guard
    ///   decorator naming one of `authGuards` (`@UseGuards(AuthGuard)`).
    /// - `none`: no authentication anywhere; never emit `401`.
    #[serde(default)]
    pub auth: AuthScope,

    /// In `per-controller` mode, the guard class names (as written inside
    /// `@UseGuards(...)`) that mark a route as authenticated.
    #[serde(default = "default_auth_guards")]
    pub auth_guards: Vec<String>,

    /// Decorators that opt a route (or its whole controller) out of `401` — e.g.
    /// `@Unprotected()`.
    #[serde(default = "default_auth_opt_out")]
    pub auth_opt_out: Vec<String>,

    /// Decorators whose presence on a route/controller implies `403`. Our role
    /// guard requires a route-level role, so `@Roles({...})` is a reliable local
    /// signal even though the guard itself is global.
    #[serde(default = "default_role_decorators")]
    pub role_decorators: Vec<String>,

    /// Emit `400` for any route with a request-body DTO, on the assumption that
    /// a global `ValidationPipe` validates it (true for every surveyed service).
    #[serde(default = "default_true")]
    pub validation: bool,

    /// Scan each handler's own body for `throw new <HttpException>(...)` and add
    /// the matching status (e.g. a `throw new UnprocessableEntityException()` in
    /// the controller → `422`). Only the handler body is read, not called
    /// services, so it is deterministic and side-effect free. Default true.
    #[serde(default = "default_true")]
    pub scan_throws: bool,

    /// Pipe class name -> the status it throws on invalid input, applied to
    /// pipes on `@Param`/`@Query`. Defaults cover the common id/date parsing
    /// pipes (which throw `404`, not `400`) and Nest's built-in parse pipes.
    #[serde(default = "default_pipes")]
    pub pipes: indexmap::IndexMap<String, u16>,

    /// Filter-level codes not derivable from any route construct (e.g. `413`
    /// from an Express body-size limit). Applied to every route, optionally
    /// gated on a path suffix. Empty by default (`500` is intentionally never a
    /// default — it is a processing failure, not a documented outcome).
    #[serde(default)]
    pub global: Vec<GlobalError>,

    /// Per-path additions for service-thrown ("Tier B") errors the controller
    /// signature cannot reveal (the lone `409`, most `422`, business `404`).
    /// Empty by default; the source-level counterpart is the `@throws` JSDoc tag.
    #[serde(default)]
    pub routes: Vec<RouteErrors>,

    /// The body every error response references in place of the built-in
    /// `{ code, message, status }` object: a project type name, or a schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<ErrorSchema>,
}

/// See `ErrorResponses::schema`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(untagged)]
pub enum ErrorSchema {
    /// A type declared in the project, lowered like a handler's return type.
    Type(String),
    /// An OpenAPI schema, used verbatim.
    Inline(serde_json::Map<String, serde_json::Value>),
}

impl<'de> Deserialize<'de> for ErrorSchema {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::String(name) => Ok(Self::Type(name)),
            serde_json::Value::Object(schema) => Ok(Self::Inline(schema)),
            other => Err(serde::de::Error::custom(format!(
                "`schema` must be a type name or an OpenAPI schema object, not {other}"
            ))),
        }
    }
}

impl Default for ErrorResponses {
    fn default() -> Self {
        Self {
            enabled: true,
            auth: AuthScope::default(),
            auth_guards: default_auth_guards(),
            auth_opt_out: default_auth_opt_out(),
            role_decorators: default_role_decorators(),
            validation: true,
            scan_throws: true,
            pipes: default_pipes(),
            global: Vec::new(),
            routes: Vec::new(),
            schema: None,
        }
    }
}

/// How authentication is wired across the service. See `ErrorResponses::auth`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AuthScope {
    /// Every route is protected by a global guard.
    #[default]
    Global,
    /// Only routes whose controller/method carries an auth-guard decorator.
    PerController,
    /// No authentication; never emit `401`.
    None,
}

/// A filter-level error applied to every route. See `ErrorResponses::global`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GlobalError {
    /// The HTTP status code to emit.
    pub status: u16,
    /// Only apply to routes whose path ends with this suffix (e.g. `/logo`).
    #[serde(default)]
    pub when_path_ends_with: Option<String>,
    /// Response description; a sensible default is used when omitted.
    #[serde(default)]
    pub description: Option<String>,
}

/// Per-path Tier-B error additions. See `ErrorResponses::routes`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteErrors {
    /// Match routes whose full path ends with this suffix (e.g. `/publish`).
    #[serde(default)]
    pub when_path_ends_with: Option<String>,
    /// Match the route whose full path equals this exactly.
    #[serde(default)]
    pub path: Option<String>,
    /// Restrict the match to a single HTTP method (e.g. `post`), so sibling
    /// routes sharing a path — `POST /owners` (which `409`/`422`s) vs
    /// `GET /owners` (which doesn't) — can be targeted independently. Matched
    /// case-insensitively. When omitted, every method on the path matches.
    #[serde(default)]
    pub method: Option<String>,
    /// Status codes to add to every matching route.
    pub add: Vec<u16>,
}

fn default_auth_guards() -> Vec<String> {
    vec!["AuthGuard".into()]
}

fn default_auth_opt_out() -> Vec<String> {
    vec!["Unprotected".into()]
}

fn default_role_decorators() -> Vec<String> {
    vec!["Roles".into()]
}

/// Pipe -> rejection status. `ParseObjectIdPipe`/`ParseDatePipe` conventionally
/// throw `404` (not the conventional `400`); Nest's built-in parse pipes and
/// `ValidationPipe` throw `400`.
fn default_pipes() -> indexmap::IndexMap<String, u16> {
    let mut m = indexmap::IndexMap::new();
    m.insert("ParseObjectIdPipe".into(), 404);
    m.insert("ParseDatePipe".into(), 404);
    m.insert("ParseEnumPipe".into(), 400);
    m.insert("ParseBoolPipe".into(), 400);
    m.insert("ParseIntPipe".into(), 400);
    m.insert("ParseFloatPipe".into(), 400);
    m.insert("ParseUUIDPipe".into(), 400);
    m.insert("ParseArrayPipe".into(), 400);
    m.insert("ValidationPipe".into(), 400);
    m
}
