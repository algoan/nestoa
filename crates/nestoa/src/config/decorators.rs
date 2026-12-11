//! The `interceptors` and `decoratorAliases` config sections.

use serde::{Deserialize, Serialize};

/// Per-interceptor handling. See `Config::interceptors`.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InterceptorConfig {
    /// Pure side-effect interceptor (logging/tracing/scrubbing) that never
    /// touches the wire shape — skip it entirely.
    #[serde(default)]
    pub ignore: bool,
    /// Request-body reshaping not expressed in `NestInterceptor<In, Out>`.
    #[serde(default)]
    pub request_body: Option<RequestBodyTransform>,
    /// Response-body override for interceptors whose wire shape cannot be
    /// recovered from `NestInterceptor<In, Out>` — typically because the
    /// transform is runtime control flow (e.g. signing the body only when the
    /// request path ends in `/signed`). The supplied schema replaces the route's
    /// response, optionally gated on a path suffix so sibling routes that share
    /// the same interceptor (array-valued `@Get([':id', ':id/signed'])`) keep their
    /// untransformed shape.
    #[serde(default)]
    pub response: Option<ResponseOverride>,
}

/// A response-schema override applied by an interceptor. See `InterceptorConfig::response`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResponseOverride {
    /// Only apply the override to routes whose path ends with this suffix (e.g.
    /// `/signed`). When omitted, the override applies to every route carrying the
    /// interceptor.
    #[serde(default)]
    pub when_path_ends_with: Option<String>,
    /// The OpenAPI schema emitted as the route's response body. Inlined verbatim.
    pub schema: serde_json::Value,
}

/// How an interceptor reshapes the incoming request body.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RequestBodyTransform {
    /// The client may send a single object or an array of them (the handler
    /// sees an array). Emitted as `anyOf: [S, { type: array, items: S }]`.
    SingleOrArray,
}

/// See `Config::decorator_aliases`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(untagged)]
pub enum DecoratorAlias {
    Kind(DecoratorAliasKind),
    Reads(DecoratorReads),
}

// By hand rather than `untagged`, whose error names no field.
impl<'de> Deserialize<'de> for DecoratorAlias {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        match serde_json::Value::deserialize(d)? {
            v @ serde_json::Value::String(_) => serde_json::from_value(v).map(Self::Kind),
            v => serde_json::from_value(v).map(Self::Reads),
        }
        .map_err(D::Error::custom)
    }
}

/// What a custom parameter decorator reads from the request, for one that
/// isn't a known kind (`@Paginate()` reading `?page` and `?limit`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecoratorReads {
    /// Query parameters keyed by name, emitted after the handler's own.
    pub query: indexmap::IndexMap<String, DeclaredParam>,
}

/// A parameter declared by `DecoratorReads`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeclaredParam {
    #[serde(deserialize_with = "schema_object")]
    pub schema: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: Option<String>,
    /// A property of the decorator's options argument that renames the
    /// parameter (`@Paginate({ perPageName: 'limit' })`). The key is the name
    /// when the property is absent.
    #[serde(default)]
    pub name_from: Option<String>,
}

fn schema_object<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<serde_json::Map<String, serde_json::Value>, D::Error> {
    match serde_json::Value::deserialize(d)? {
        serde_json::Value::Object(schema) => Ok(schema),
        other => Err(serde::de::Error::custom(format!(
            "`schema` must be an OpenAPI schema object, not {other}"
        ))),
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DecoratorAliasKind {
    /// Treat as @Body
    Body,
    /// Treat as @Query
    Query,
    /// Treat as @Param
    Param,
    /// Treat as @Headers
    Header,
    /// Synthesised "request user" parameter — dropped from the route signature.
    User,
    /// Drop from the route signature entirely.
    Ignore,
}
