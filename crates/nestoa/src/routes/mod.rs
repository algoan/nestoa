use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use swc_ecma_ast::{Class, ClassMember, MethodKind, TsEntityName, TsTypeRef};

use crate::config::{Config, ErrorSchema};
use crate::globalprefix::{Bootstrap, Version};
use crate::schema::{ComponentSchemas, SchemaCtx, wire_schema};
use crate::symbols::Project;

mod decorators;
mod document;
mod handler_body;
mod method;
mod param_merge;
mod params;
mod paths;
mod uploads;

use decorators::{collect_interceptors, has_any_decorator, has_use_guards};
use uploads::Upload;

pub(crate) use decorators::first_arg;
pub use document::to_openapi;
pub(crate) use document::{module_classes, reachable_schemas};
pub(crate) use paths::{openapi_params, prop_name_text, strip_suffix_ci};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
    /// Reachable only through `@All`: NestJS has no `@Trace()` decorator.
    Trace,
}

impl HttpMethod {
    pub fn as_lower(self) -> &'static str {
        match self {
            HttpMethod::Get => "get",
            HttpMethod::Post => "post",
            HttpMethod::Put => "put",
            HttpMethod::Patch => "patch",
            HttpMethod::Delete => "delete",
            HttpMethod::Head => "head",
            HttpMethod::Options => "options",
            HttpMethod::Trace => "trace",
        }
    }
    fn from_decorator(name: &str) -> Option<HttpMethod> {
        Some(match name {
            "Get" => HttpMethod::Get,
            "Post" => HttpMethod::Post,
            "Put" => HttpMethod::Put,
            "Patch" => HttpMethod::Patch,
            "Delete" => HttpMethod::Delete,
            "Head" => HttpMethod::Head,
            "Options" => HttpMethod::Options,
            _ => return None,
        })
    }
}

/// The operations an `@All` handler answers: the router's `all` route matches
/// every method, TRACE included.
const ALL_METHODS: [HttpMethod; 8] = [
    HttpMethod::Get,
    HttpMethod::Post,
    HttpMethod::Put,
    HttpMethod::Patch,
    HttpMethod::Delete,
    HttpMethod::Head,
    HttpMethod::Options,
    HttpMethod::Trace,
];

/// A handler's HTTP-verb decorator: a single method, `@All`, or `@Sse`.
#[derive(Clone, Copy)]
enum VerbDecorator {
    One(HttpMethod),
    All,
    /// A `GET` streaming server-sent events.
    Sse,
}

impl VerbDecorator {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "All" => Some(Self::All),
            "Sse" => Some(Self::Sse),
            _ => HttpMethod::from_decorator(name).map(Self::One),
        }
    }

    fn methods(&self) -> &[HttpMethod] {
        match self {
            Self::One(m) => std::slice::from_ref(m),
            Self::All => &ALL_METHODS,
            Self::Sse => &[HttpMethod::Get],
        }
    }

    /// NestJS's status when no `@HttpCode` is set: 201 for `@Post`, 200 for
    /// everything else — `@All` included, even when it answers a POST.
    fn default_status(self) -> u16 {
        match self {
            Self::One(HttpMethod::Post) => 201,
            _ => 200,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Route {
    pub method: HttpMethod,
    pub path: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub deprecated: bool,
    pub parameters: Vec<RouteParam>,
    pub request_body: Option<RequestBody>,
    pub response: Option<Value>,
    /// The media type of `response`.
    pub response_media_type: String,
    pub status_code: u16,
    /// Set by `@Redirect`: the success response is a redirect with a
    /// `Location` header.
    pub redirect: bool,
    pub security: AuthRequirement,
    pub tags: Vec<String>,
    /// Error responses (`status -> description`), reconstructed from guards,
    /// pipes, validation, and declared throws. Every one references the shared
    /// `Error` component. Sorted by status for deterministic output.
    pub errors: BTreeMap<u16, String>,
    /// Registered by `@All` rather than an explicit verb decorator. Between
    /// the two, whichever was registered first serves the method.
    pub catch_all: bool,
    /// `Controller.method`, for diagnostics.
    pub handler: String,
    /// The file declaring the handler, which tells apart two controllers of
    /// the same name.
    pub file: PathBuf,
}

#[derive(Debug, Clone)]
pub struct RouteParam {
    pub name: String,
    pub location: ParamLocation,
    pub required: bool,
    pub schema: Value,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamLocation {
    Path,
    Query,
    Header,
}

#[derive(Debug, Clone)]
pub struct RequestBody {
    pub schema: Value,
    pub required: bool,
    pub description: Option<String>,
    pub media_type: &'static str,
}

/// Whether an operation needs the configured security scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthRequirement {
    None,
    Required,
    /// Credentials are read when sent, as by an optional `Authorization`
    /// header.
    Optional,
}

const JSON: &str = "application/json";
const MULTIPART: &str = "multipart/form-data";

/// What a controller contributes to each of its handlers' routes.
struct ClassCtx<'c> {
    name: &'c str,
    base_paths: &'c [String],
    tag: &'c str,
    /// `@UseInterceptors(...)` on the controller, which run before the
    /// method's own.
    interceptors: Vec<String>,
    /// `@Controller({ version })`: the versions of handlers declaring none.
    versions: Option<Vec<Version>>,
    opted_out: bool,
    has_roles: bool,
    guarded: bool,
    /// File-upload interceptors in the controller's `@UseInterceptors`.
    uploads: Vec<Upload>,
}

pub struct Extractor<'a> {
    pub config: &'a Config,
    /// What `main.ts` configures about route paths.
    pub bootstrap: &'a Bootstrap,
    pub project: &'a Project,
    /// The originally-discovered source files. Controllers are only looked for
    /// here, so package declarations pulled into the symbol table for type
    /// resolution cannot introduce phantom routes.
    pub entry_files: &'a [PathBuf],
    pub components: &'a mut ComponentSchemas,
}

impl<'a> Extractor<'a> {
    pub fn extract_all(&mut self) -> Vec<Route> {
        let mut routes = Vec::new();
        let files: Vec<PathBuf> = self.entry_files.to_vec();
        for file in &files {
            if !self.project.files.contains_key(file) {
                continue;
            }
            let parsed = &self.project.files[file];
            for (name, class) in module_classes(file, &parsed.module) {
                if let Some(base_paths) = self.controller_base_paths(file, &name, class) {
                    let class_tag = strip_suffix_ci(&name, "Controller").to_string();
                    self.extract_class(file, &name, class, &base_paths, &class_tag, &mut routes);
                }
            }
        }
        let er = &self.config.error_responses;
        if let (true, Some(ErrorSchema::Type(name))) = (er.enabled, &er.schema) {
            self.components.error_body = self.error_body(name);
        }
        routes
    }

    /// Lower the type `errorResponses.schema` names, looked up among the
    /// entry files first, then the other files read. A name that is missing,
    /// or declared in several files of the first tier that has it, warns and
    /// leaves the built-in body.
    fn error_body(&mut self, name: &str) -> Option<Value> {
        let project = self.project;
        let declaring = |files: &mut dyn Iterator<Item = &PathBuf>| {
            let mut found: Vec<PathBuf> = files
                .filter(|f| {
                    project
                        .symbols
                        .get(*f)
                        .is_some_and(|s| s.declared.contains_key(name))
                })
                .cloned()
                .collect();
            found.sort();
            found.dedup();
            found
        };
        let mut found = declaring(&mut self.entry_files.iter());
        if found.is_empty() {
            found = declaring(
                &mut project
                    .symbols
                    .keys()
                    .filter(|f| !self.entry_files.contains(f)),
            );
        }
        let file = match found.as_slice() {
            [file] => file.clone(),
            [] => {
                crate::diag::warn(format!(
                    "errorResponses.schema: no type {name:?} is declared in the project; \
                     using the built-in error body"
                ));
                return None;
            }
            files => {
                let files: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
                crate::diag::warn(format!(
                    "errorResponses.schema: type {name:?} is declared in several files ({}); \
                     using the built-in error body",
                    files.join(", ")
                ));
                return None;
            }
        };
        let mut ctx = SchemaCtx {
            project,
            components: self.components,
            type_env: None,
            inline_generics: false,
            current_owner: None,
            instantiating: Vec::new(),
            passthrough_types: &self.config.passthrough_types,
        };
        Some(wire_schema(ctx.named_type_to_schema(&file, name)))
    }

    fn extract_class(
        &mut self,
        file: &Path,
        class_name: &str,
        class: &Class,
        base_paths: &[String],
        tag: &str,
        out: &mut Vec<Route>,
    ) {
        // Controller-level error signals: a decorator on the class applies to
        // every method (auth opt-out, roles, and — in per-controller auth mode —
        // an `@UseGuards(AuthGuard)`). Computed to plain bools so no borrow of
        // `self.config` is held across the `&mut self` calls in the loop below.
        let er = &self.config.error_responses;
        let class_ctx = ClassCtx {
            name: class_name,
            base_paths,
            tag,
            interceptors: collect_interceptors(&class.decorators),
            versions: match self.decorator_option(file, &class.decorators, "Controller", "version")
            {
                // Like `@Version`, it overrides the default version.
                Some(None) if self.bootstrap.versioning.is_some() => {
                    crate::diag::warn(format!(
                        "{class_name}: cannot evaluate its controller version; its routes are left out"
                    ));
                    return;
                }
                versions => versions.flatten(),
            },
            opted_out: has_any_decorator(&class.decorators, &er.auth_opt_out),
            has_roles: has_any_decorator(&class.decorators, &er.role_decorators),
            guarded: has_use_guards(&class.decorators, &er.auth_guards),
            uploads: self.uploads(file, &class.decorators),
        };
        let mut seen = std::collections::HashSet::new();
        let mut owner = (file.to_path_buf(), None::<crate::symbols::Shared<Class>>);
        // Classes already walked, by file and position, in case of a cycle.
        let mut walked = std::collections::HashSet::new();
        loop {
            let class: &Class = owner.1.as_deref().unwrap_or(class);
            if !walked.insert((owner.0.clone(), class.span.lo)) {
                break;
            }
            // A method the subclass redeclares shadows the base one. Names are
            // recorded once the whole class is read: an overload signature
            // comes before the decorated implementation of the same name.
            let mut declared = Vec::new();
            for member in &class.body {
                let ClassMember::Method(m) = member else {
                    continue;
                };
                let name = prop_name_text(&m.key);
                // NestJS reads handlers off the prototype: statics are neither
                // routes nor shadow inherited ones.
                if m.is_static {
                    continue;
                }
                if matches!(m.kind, MethodKind::Method)
                    && m.function.body.is_some()
                    && (name.is_empty() || !seen.contains(&name))
                {
                    self.extract_method(&owner.0, m, &class_ctx, out);
                }
                // A computed key (`['list']()`) has no static name to shadow by.
                if !name.is_empty() {
                    declared.push(name);
                }
            }
            seen.extend(declared);
            let Some(base) = self.base_class(&owner.0, class) else {
                break;
            };
            owner = (base.0, Some(base.1));
        }
    }

    /// The class `class` extends, with its file, when it is a named class
    /// (`Base`, or a namespace member such as `Crud.Base`).
    fn base_class(
        &self,
        file: &Path,
        class: &Class,
    ) -> Option<(PathBuf, crate::symbols::Shared<Class>)> {
        let name = crate::constval::dotted_name(class.super_class.as_deref()?)?;
        match self.project.resolve(file, &name)? {
            (base_file, crate::symbols::Symbol::Class(c)) => Some((base_file, c)),
            _ => None,
        }
    }
}

// Avoid dead-code warning on TsTypeRef helper used elsewhere.
#[allow(dead_code)]
fn _silence_unused(_: &TsEntityName, _: &TsTypeRef) {}

#[cfg(test)]
mod tests;
