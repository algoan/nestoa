use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

mod asyncapi;
mod errors;

pub use asyncapi::{AsyncApi, Publisher};
pub use errors::{AuthScope, ErrorResponses, ErrorSchema, GlobalError, RouteErrors, Security};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    /// Directories or files to scan. Defaults to ["src"].
    #[serde(default = "default_include")]
    pub include: Vec<String>,

    /// Glob patterns to exclude.
    #[serde(default = "default_exclude")]
    pub exclude: Vec<String>,

    /// Output file path for the generated OpenAPI document.
    #[serde(default = "default_output")]
    pub output: PathBuf,

    /// Output format. "json" or "yaml". Inferred from the output extension if omitted.
    #[serde(default)]
    pub format: Option<OutputFormat>,

    /// OpenAPI version the document is emitted for. `3.1.0` (the default) is
    /// the dialect the analyser lowers types into; `3.0.3` runs the emitted
    /// document through `dialect::downgrade_to_30` so it validates against the
    /// older schema. See that module for what the downgrade can and cannot
    /// preserve.
    #[serde(default)]
    pub openapi_version: OpenApiVersion,

    /// Global API base path prepended to every route.
    #[serde(default)]
    pub base_path: Option<String>,

    /// Auto-detect `app.setGlobalPrefix(...)` from the bootstrap file (e.g.
    /// `src/main.ts`) and use it as the base path when `basePath` is not set.
    /// Defaults to true.
    #[serde(default = "default_true")]
    pub detect_global_prefix: bool,

    /// OpenAPI document metadata.
    #[serde(default)]
    pub info: Info,

    /// Resolve TypeScript `compilerOptions.paths` aliases (e.g. workspace
    /// packages like `@acme/core` that map to in-repo `libs/*/src`). Reads the
    /// project's `tsconfig.json`, following `extends`. Defaults to true.
    #[serde(default = "default_true")]
    pub resolve_tsconfig_paths: bool,

    /// Explicit tsconfig file to read `paths` from (relative to the project root
    /// or absolute). Defaults to `tsconfig.json` in the project root.
    #[serde(default)]
    pub tsconfig: Option<PathBuf>,

    /// node_modules package names (glob patterns) whose TypeScript declarations
    /// should be parsed so their exported types resolve to real schemas instead
    /// of `x-unresolved`. For example `["@acme/*"]` pulls in the typings of
    /// every `@acme` package referenced by a route. Empty by default, so no
    /// third-party packages are inlined unless explicitly opted in.
    #[serde(default)]
    pub resolve_packages: Vec<String>,

    /// Generic wrapper type names to treat as transparent: each is lowered to
    /// its first type argument, discarding the wrapper. This is the config-driven
    /// counterpart to the built-in passthrough types (`Promise`, `Observable`,
    /// `Partial`, …) and covers project- or library-specific wrappers whose API
    /// surface is just the type they wrap — e.g. mongoose's
    /// `PopulatedDoc<T>` (`T | RawId`), where only the populated `T` is
    /// meaningful. `Foo<T>` with `["Foo"]` here lowers exactly as `T` would.
    #[serde(default)]
    pub passthrough_types: Vec<String>,

    /// Extra decorator-name aliases mapped to known handlers, or to the query
    /// parameters the decorator reads. Lets users wire in custom decorators
    /// without modifying the tool. For example, mapping a project-specific
    /// `@MyAuthUser` to the `user` parameter kind tells the tool to drop that
    /// parameter from the route signature.
    #[serde(default)]
    pub decorator_aliases: indexmap::IndexMap<String, DecoratorAlias>,

    /// Per-interceptor handling, keyed by the interceptor class name as written
    /// in `@UseInterceptors(...)`. The response shape is normally inferred from
    /// the interceptor's `NestInterceptor<In, Out>` type arguments; this map
    /// lets users silence pure side-effect interceptors (`ignore`) and declare
    /// request-body reshaping that the type signature cannot express.
    #[serde(default)]
    pub interceptors: indexmap::IndexMap<String, InterceptorConfig>,

    /// Automatic error-response generation. Every field has a recon-grounded
    /// default, so an absent `errorResponses` still emits the deterministic
    /// ("Tier A") set. See `ErrorResponses`.
    #[serde(default)]
    pub error_responses: ErrorResponses,

    /// The security scheme of authenticated operations, which
    /// `errorResponses`' `auth`, `authGuards` and `authOptOut` pick out.
    #[serde(default)]
    pub security: Security,

    /// The AsyncAPI document of the service's message events, written beside
    /// the OpenAPI one when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asyncapi: Option<AsyncApi>,
}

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

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Json,
    Yaml,
}

/// OpenAPI version to emit. See `Config::openapi_version`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum OpenApiVersion {
    /// JSON Schema 2020-12 dialect: `type: [T, "null"]`, tuples as
    /// `prefixItems`. What the analyser lowers into natively.
    #[default]
    #[serde(rename = "3.1.0")]
    #[value(name = "3.1.0")]
    V31,
    /// The 3.0.3 subset: `nullable: true`, no `"null"` type, no tuples.
    #[serde(rename = "3.0.3")]
    #[value(name = "3.0.3")]
    V30,
}

impl OpenApiVersion {
    /// The version string written to the document's `openapi` field.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V31 => "3.1.0",
            Self::V30 => "3.0.3",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Info {
    #[serde(default = "default_title")]
    pub title: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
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

fn default_include() -> Vec<String> {
    vec!["src".into()]
}

fn default_exclude() -> Vec<String> {
    vec![
        "**/node_modules/**".into(),
        "**/dist/**".into(),
        "**/*.spec.ts".into(),
        "**/*.test.ts".into(),
        "**/*.e2e-spec.ts".into(),
    ]
}

fn default_output() -> PathBuf {
    PathBuf::from("openapi.json")
}

fn default_title() -> String {
    "API".into()
}

fn default_version() -> String {
    "0.0.0".into()
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            include: default_include(),
            exclude: default_exclude(),
            output: default_output(),
            format: None,
            openapi_version: OpenApiVersion::default(),
            base_path: None,
            detect_global_prefix: true,
            resolve_tsconfig_paths: true,
            tsconfig: None,
            resolve_packages: Vec::new(),
            passthrough_types: Vec::new(),
            info: Info {
                title: default_title(),
                version: default_version(),
                description: None,
            },
            decorator_aliases: indexmap::IndexMap::new(),
            interceptors: indexmap::IndexMap::new(),
            error_responses: ErrorResponses::default(),
            security: Security::default(),
            asyncapi: None,
        }
    }
}

impl Config {
    /// Load `explicit` (a path as given on the command line, so relative to
    /// the process CWD), or else the first `nestoa.config.*` in `project_root`.
    pub fn load(explicit: Option<&Path>, project_root: &Path) -> Result<Self> {
        let path = match explicit {
            Some(p) if !p.is_file() => bail!("config file {} not found", p.display()),
            Some(p) => p.to_path_buf(),
            None => {
                let found = [
                    "nestoa.config.json",
                    "nestoa.config.yaml",
                    "nestoa.config.yml",
                ]
                .iter()
                .map(|n| project_root.join(n))
                .find(|p| p.is_file());
                let Some(found) = found else {
                    return Ok(Config::default());
                };
                found
            }
        };
        let value = load_value(&path, &mut Vec::new())?;
        serde_json::from_value(value).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn output_format(&self) -> OutputFormat {
        self.format.unwrap_or_else(|| format_of(&self.output))
    }
}

fn format_of(output: &Path) -> OutputFormat {
    match output
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("yaml") | Some("yml") => OutputFormat::Yaml,
        _ => OutputFormat::Json,
    }
}

/// Read a config file into a JSON value, resolving an optional `extends` by
/// deep-merging this config on top of the base it extends. `extends` is a path
/// relative to the config file's own directory and may be chained (a base may
/// itself extend another). The `extends` key is stripped from the result so it
/// never reaches `Config`, which denies unknown fields. JSON and YAML configs
/// are both parsed through `serde_json::Value`, giving one merge medium.
/// `chain` holds the files already being loaded, so a cycle is reported
/// instead of recursing forever.
fn load_value(path: &Path, chain: &mut Vec<PathBuf>) -> Result<serde_json::Value> {
    let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if let Some(start) = chain.iter().position(|p| *p == key) {
        let cycle: Vec<String> = chain[start..]
            .iter()
            .chain(std::iter::once(&key))
            .map(|p| p.display().to_string())
            .collect();
        bail!("\"extends\" cycle: {}", cycle.join(" -> "));
    }
    chain.push(key);
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut value: serde_json::Value = if path.extension().and_then(|s| s.to_str()) == Some("json")
    {
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?
    } else {
        serde_yaml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?
    };

    let extends = value.as_object_mut().and_then(|map| map.remove("extends"));
    if let Some(extends) = extends {
        let rel = extends
            .as_str()
            .with_context(|| format!("\"extends\" in {} must be a string path", path.display()))?;
        let base_path = path.parent().unwrap_or_else(|| Path::new(".")).join(rel);
        let mut base = load_value(&base_path, chain)
            .with_context(|| format!("resolving \"extends\" from {}", path.display()))?;
        merge_value(&mut base, value);
        return Ok(base);
    }
    Ok(value)
}

/// Deep-merge `over` onto `base`: object keys merge recursively; arrays and
/// scalars from `over` replace their counterpart in `base` wholesale (so
/// list-valued keys like `resolvePackages`/`include` override cleanly).
fn merge_value(base: &mut serde_json::Value, over: serde_json::Value) {
    match (base, over) {
        (serde_json::Value::Object(base_map), serde_json::Value::Object(over_map)) => {
            for (k, v) in over_map {
                match base_map.get_mut(&k) {
                    Some(existing) => merge_value(existing, v),
                    None => {
                        base_map.insert(k, v);
                    }
                }
            }
        }
        (base_slot, over) => *base_slot = over,
    }
}

#[cfg(test)]
mod tests;
