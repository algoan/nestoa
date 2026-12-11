use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use swc_common::Spanned;
use swc_ecma_ast::{
    Callee, Class, ClassMember, Decorator, Expr, Function, Lit, MethodKind, Param, Pat, PropName,
    TsEntityName, TsType, TsTypeRef,
};
use swc_ecma_visit::{Visit, VisitWith};

use crate::config::{
    AuthScope, Config, DecoratorAlias, DecoratorAliasKind, DecoratorReads, ErrorSchema,
    OpenApiVersion,
};
use crate::constval::object_value;
use crate::dialect::{self, is_instance_data, is_name_keyed_map};
use crate::errors;
use crate::globalprefix::{Bootstrap, Version, versions};
use crate::interceptors::{
    Rewrite, interceptor_class_names, request_body_transform, response_override, rewrite_response,
};
use crate::jsdoc::JsDoc;
use crate::schema::{
    ComponentSchemas, SchemaCtx, decorator_name, describe, is_never_schema, wire_schema,
};
use crate::symbols::Project;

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

/// What a file-upload interceptor (`FileInterceptor('cover')`) reads from a
/// multipart body.
#[derive(Clone)]
enum Upload {
    Fields(Vec<FileField>),
    /// `AnyFilesInterceptor`: files under any field name.
    Any,
}

#[derive(Clone)]
struct FileField {
    name: String,
    array: bool,
    max_count: Option<Value>,
    /// The single field of a `FileInterceptor`/`FilesInterceptor`, which a
    /// non-optional `@UploadedFile()`/`@UploadedFiles()` parameter requires.
    single: bool,
}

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

    /// The routes of one handler method of a controller, declared in `file`
    /// (the controller's, or a base class's).
    fn extract_method(
        &mut self,
        file: &Path,
        m: &swc_ecma_ast::ClassMethod,
        class: &ClassCtx,
        out: &mut Vec<Route>,
    ) {
        let (class_name, base_paths, tag) = (class.name, class.base_paths, class.tag);
        let class_interceptors = &class.interceptors;
        let (class_opted_out, class_has_roles, class_guarded) =
            (class.opted_out, class.has_roles, class.guarded);
        // Decorators apply bottom-up, so with several verb decorators the
        // topmost one is applied last and is the one NestJS registers.
        let mut http: Option<(VerbDecorator, &Decorator)> = None;
        let mut deprecated = false;
        let mut http_code: Option<u16> = None;
        // `@Redirect(url, status)` answers with its own status, 302 by
        // default, whatever `@HttpCode` says.
        let mut redirect_code: Option<u16> = None;
        let mut content_type: Option<String> = None;
        for d in &m.function.decorators {
            let name = decorator_name(d);
            if let Some(verb) = VerbDecorator::from_name(&name) {
                if http.is_none() {
                    http = Some((verb, d));
                }
                continue;
            }
            match name.as_str() {
                "HttpCode" => http_code = first_arg(d).and_then(|e| self.status_value(file, e)),
                // Decorators apply bottom-up: the topmost redirect is sent.
                "Redirect" if redirect_code.is_none() => {
                    redirect_code = Some(
                        nth_arg(d, 1)
                            .and_then(|e| self.status_value(file, e))
                            .unwrap_or(302),
                    );
                }
                "Header" => {
                    let arg = |i| {
                        nth_arg(d, i).and_then(|e| crate::constval::string(self.project, file, e))
                    };
                    // Headers are set bottom-up, so the topmost one is sent.
                    if content_type.is_none()
                        && arg(0).is_some_and(|h| h.eq_ignore_ascii_case("Content-Type"))
                    {
                        content_type = arg(1);
                    }
                }
                _ => {}
            }
        }
        let Some((verb, verb_decorator)) = http else {
            return;
        };
        let handler = format!("{class_name}.{}", prop_name_text(&m.key));
        let Some(sub_paths) = self.decorator_paths(file, verb_decorator, &handler) else {
            return;
        };
        let mut interceptor_names = class_interceptors.clone();
        interceptor_names.extend(collect_interceptors(&m.function.decorators));
        // A controller and/or a route may declare multiple paths; the
        // effective routes are the cross product. A route with no path
        // argument contributes a single `None` sub-path.
        let sub_opts: Vec<Option<&str>> = if sub_paths.is_empty() {
            vec![None]
        } else {
            sub_paths.iter().map(|s| Some(s.as_str())).collect()
        };
        // With URI versioning, each version the handler answers adds a
        // segment after the global prefix (`/api/v2/items`).
        let segments: Vec<String> = match &self.bootstrap.versioning {
            Some(versioning) => {
                let declared = m
                    .function
                    .decorators
                    .iter()
                    .find(|d| decorator_name(d) == "Version");
                // An explicit `@Version` overrides the controller's and the
                // default, so one that can't be read leaves the routes out.
                let own = match declared {
                    Some(d) => match first_arg(d).and_then(|e| versions(self.project, file, e)) {
                        Some(v) => Some(v),
                        None => {
                            crate::diag::warn(format!(
                                "{handler}: cannot evaluate its @Version; its routes are left out"
                            ));
                            return;
                        }
                    },
                    None => None,
                };
                own.or_else(|| class.versions.clone())
                    .unwrap_or_else(|| versioning.default_versions.clone())
                    .iter()
                    .map(|v| versioning.segment(v))
                    .collect()
            }
            None => vec![String::new()],
        };
        let mut full_paths: Vec<(HttpMethod, ConcretePath)> = Vec::new();
        for &method in verb.methods() {
            for segment in &segments {
                for base in base_paths {
                    for sub in &sub_opts {
                        let route = join_paths(None, base, *sub);
                        let prefix = self
                            .config
                            .base_path
                            .as_deref()
                            .filter(|_| !self.bootstrap.excludes(method.as_lower(), &route))
                            .unwrap_or_default();
                        let lead = format!(
                            "{}{}",
                            normalize_segment(prefix),
                            normalize_segment(segment)
                        );
                        for path in concrete_paths(&join_paths(Some(&lead), base, *sub)) {
                            let entry = (method, path);
                            if !full_paths.contains(&entry) {
                                full_paths.push(entry);
                            }
                        }
                    }
                }
            }
        }

        // JSDoc on the method
        let mut method_doc = JsDoc::default();
        if let Some(doc) = self
            .project
            .files
            .get(file)
            .and_then(|f| f.docs.jsdoc(m.span.lo))
        {
            method_doc = doc;
        }
        if method_doc.deprecated {
            deprecated = true;
        }

        // Parameters
        let mut params: Vec<RouteParam> = Vec::new();
        let mut declared: Vec<RouteParam> = Vec::new();
        let mut request_body: Option<RequestBody> = None;
        let mut body_fields: Vec<BodyField> = Vec::new();
        // `@Headers('Authorization')`: `Some(required)`.
        let mut reads_authorization: Option<bool> = None;
        let mut file_param_required = false;
        for p in &m.function.params {
            if p.decorators
                .iter()
                .any(|d| matches!(decorator_name(d).as_str(), "UploadedFile" | "UploadedFiles"))
            {
                file_param_required |= !extract_pat(&p.pat).optional;
            }
            if let Some(parsed) = self.classify_param(file, p, &method_doc) {
                match parsed {
                    ParsedParam::Routed(rps) => {
                        for rp in rps {
                            add_param(&mut params, rp, self.components);
                        }
                    }
                    ParsedParam::Declared(rps) => declared.extend(rps),
                    ParsedParam::Body(b) => request_body = Some(b),
                    ParsedParam::BodyField(f) => body_fields.push(f),
                    ParsedParam::Authorization { required } => {
                        reads_authorization = Some(reads_authorization == Some(true) || required);
                    }
                    ParsedParam::Ignored => {}
                }
            }
        }
        for rp in declared {
            add_param(&mut params, rp, self.components);
        }
        // `@Body('field')` reads one property of the body; a whole-body
        // `@Body()` alongside already describes all of them.
        if request_body.is_none() && !body_fields.is_empty() {
            request_body = Some(body_from_fields(body_fields));
        }
        // Interceptors may accept a request body in a different shape than
        // the handler's `@Body` parameter (e.g. single-object-or-array).
        if let Some(body) = request_body.as_mut() {
            request_body_transform(self.config, &interceptor_names, body);
        }
        // A global `ValidationPipe` validates the `@Body`, not the files.
        let has_body = request_body.is_some();
        let mut uploads = class.uploads.clone();
        uploads.extend(self.uploads(file, &m.function.decorators));
        if !uploads.is_empty() {
            request_body = Some(multipart_body(
                request_body,
                &uploads,
                file_param_required,
                self.components,
            ));
        }

        // Response type. An interceptor may reshape the wire response (e.g.
        // pagination); when it does, the rewritten schema replaces the
        // declared return type — and we skip lowering the declared type at
        // all so its now-unreferenced components don't leak into the doc.
        // `@Sse` marks an event stream even under another verb decorator.
        let sse = m
            .function
            .decorators
            .iter()
            .any(|d| decorator_name(d) == "Sse");
        let declared_return = m.function.return_type.as_ref().map(|r| &*r.type_ann);
        // A handler returning a value its signature doesn't type.
        let mut untyped_return = false;
        let (response_value, response_media_type) = if redirect_code.is_some() {
            (None, JSON.to_string())
        } else if sse {
            (
                Some(json!({ "type": "string" })),
                "text/event-stream".to_string(),
            )
        } else {
            let project = self.project;
            let rewritten = if interceptor_names.is_empty() {
                None
            } else {
                rewrite_response(
                    self.project,
                    self.config,
                    file,
                    declared_return,
                    &interceptor_names,
                    self.components,
                    |f, t| is_streamable_file(project, f, t),
                )
            };
            let binary = || {
                (
                    Some(json!({ "type": "string", "format": "binary" })),
                    content_type
                        .clone()
                        .unwrap_or_else(|| "application/octet-stream".to_string()),
                )
            };
            let json_type = || content_type.clone().unwrap_or_else(|| JSON.to_string());
            match rewritten {
                Some(Rewrite::Schema(schema)) => (Some(schema), json_type()),
                Some(Rewrite::File) => binary(),
                Some(Rewrite::Empty) => (None, json_type()),
                None if declared_return.is_some_and(|t| is_streamable_file(project, file, t)) => {
                    binary()
                }
                None => {
                    let mut ctx = SchemaCtx {
                        project: self.project,
                        components: self.components,
                        type_env: None,
                        inline_generics: false,
                        current_owner: None,
                        instantiating: Vec::new(),
                        passthrough_types: &self.config.passthrough_types,
                    };
                    let response = declared_return.and_then(|t| {
                        let schema = ctx.ts_type_to_schema(file, t);
                        // A handler returning `never` always throws: no body.
                        (!schema.is_null() && schema != json!({}) && !is_never_schema(&schema))
                            .then_some(schema)
                    });
                    untyped_return = declared_return.is_none()
                        && !sends_its_own_response(&m.function)
                        && returns_a_value(&m.function);
                    (response, json_type())
                }
            }
        };

        // `@route-mapping` lets one method serving several paths return a
        // distinct schema per path, keyed by a trailing path suffix. Resolve
        // each mapped type once (resolution registers components), then match
        // it against each concrete path below.
        let route_mapping: Vec<(String, Value)> = if method_doc.route_mapping.is_empty() {
            Vec::new()
        } else {
            let mut ctx = SchemaCtx {
                project: self.project,
                components: self.components,
                type_env: None,
                inline_generics: false,
                current_owner: None,
                instantiating: Vec::new(),
                passthrough_types: &self.config.passthrough_types,
            };
            method_doc
                .route_mapping
                .iter()
                .map(|(suffix, type_name)| {
                    (suffix.clone(), ctx.named_type_to_schema(file, type_name))
                })
                .collect()
        };

        // Nest writes an event stream's head with 200, whatever `@HttpCode` says.
        let status_code = redirect_code
            .or(sse.then_some(200))
            .or(http_code)
            .unwrap_or(verb.default_status());

        // Error-response signals for this method (path-independent parts).
        // The auth opt-out and role decorators apply if present on either the
        // method or its controller; `auth_active` follows the configured
        // scope. Pipe names come from every parameter's decorators.
        let er = &self.config.error_responses;
        let opted_out =
            class_opted_out || has_any_decorator(&m.function.decorators, &er.auth_opt_out);
        let has_roles =
            class_has_roles || has_any_decorator(&m.function.decorators, &er.role_decorators);
        let auth_active = match er.auth {
            AuthScope::Global => true,
            AuthScope::PerController => {
                class_guarded || has_use_guards(&m.function.decorators, &er.auth_guards)
            }
            AuthScope::None => false,
        };
        let security = match reads_authorization {
            _ if auth_active && !opted_out => AuthRequirement::Required,
            Some(true) => AuthRequirement::Required,
            Some(false) => AuthRequirement::Optional,
            None => AuthRequirement::None,
        };
        let pipe_names: Vec<String> = m
            .function
            .params
            .iter()
            .flat_map(param_pipe_names)
            .collect();
        let scanned_throws: Vec<u16> = if er.scan_throws {
            scanned_throw_statuses(&m.function)
        } else {
            Vec::new()
        };

        // Per-path response is filled in below: an interceptor may override
        // it for only some of the route's sibling paths (e.g. a signing
        // interceptor that rewrites the body solely on the `/signed` variant).
        let template = Route {
            method: HttpMethod::Get,
            path: String::new(),
            summary: method_doc.summary.clone(),
            description: method_doc.description.clone(),
            deprecated,
            parameters: params,
            request_body,
            response: None,
            response_media_type,
            status_code,
            redirect: redirect_code.is_some(),
            security,
            tags: vec![tag.to_string()],
            errors: BTreeMap::new(),
            catch_all: matches!(verb, VerbDecorator::All),
            handler,
            file: file.to_path_buf(),
        };
        let mut undocumented_body = false;
        for (method, concrete) in &full_paths {
            let method = *method;
            let full_path = concrete.path.clone();
            // A `@route-mapping` match is the most specific author intent, so
            // it wins over an interceptor override or the declared return type.
            let overridden = route_mapping
                .iter()
                .find(|(suffix, _)| path_matches_suffix(&full_path, suffix))
                .map(|(_, schema)| schema.clone())
                .or_else(|| response_override(self.config, &interceptor_names, &full_path));
            // An overriding schema is a JSON payload, not the file or stream.
            let response_media_type = match &overridden {
                Some(_) => content_type.clone().unwrap_or_else(|| JSON.to_string()),
                None => template.response_media_type.clone(),
            };
            // `void`, `undefined` or `never`, whichever source gave it: no body.
            let response = overridden
                .or_else(|| response_value.clone())
                .filter(|s| !s.is_null() && !is_never_schema(s))
                .filter(|_| !template.redirect);
            undocumented_body |= untyped_return
                && response.is_none()
                && method != HttpMethod::Head
                && !bodiless(status_code);
            let signals = errors::RouteSignals {
                auth_active,
                auth_opted_out: opted_out,
                has_roles,
                has_body,
                pipes: &pipe_names,
                throws: &method_doc.throws,
                scanned_throws: &scanned_throws,
                method: method.as_lower(),
                path: &full_path,
            };
            let route_errors = errors::compute(&signals, er);
            out.push(Route {
                method,
                parameters: with_patterns(
                    params_for_path(&template.parameters, &full_path),
                    &concrete.patterns,
                ),
                path: full_path,
                response,
                response_media_type,
                errors: route_errors,
                ..template.clone()
            });
        }
        if undocumented_body {
            crate::diag::warn(format!(
                "{}: no return type; its response body is left undocumented",
                template.handler
            ));
        }
    }

    /// The controller's base path(s), or `None` if the class is not a
    /// `@Controller` or its path can't be evaluated. A bare `@Controller()`
    /// yields a single empty path; `@Controller(['a', 'b'])` mounts the
    /// controller at each.
    fn controller_base_paths(&self, file: &Path, name: &str, class: &Class) -> Option<Vec<String>> {
        let d = class
            .decorators
            .iter()
            .find(|d| decorator_name(d) == "Controller")?;
        let paths = self.decorator_paths(file, d, name)?;
        Some(if paths.is_empty() {
            vec![String::new()]
        } else {
            paths
        })
    }

    /// The versions the `key` option of a `@<decorator>({ ... })` names.
    /// `None` when the option is absent, `Some(None)` when it can't be read.
    fn decorator_option(
        &self,
        file: &Path,
        decorators: &[Decorator],
        decorator: &str,
        key: &str,
    ) -> Option<Option<Vec<Version>>> {
        let d = decorators.iter().find(|d| decorator_name(d) == decorator)?;
        let mut holder = None;
        let (decl_file, o) =
            crate::globalprefix::options_object(self.project, file, first_arg(d)?, &mut holder)?;
        Some(versions(self.project, &decl_file, &object_value(o, key)?))
    }

    /// The path(s) a `@Controller`/verb decorator's first argument names: a
    /// string, an array, an expression `constval` evaluates (`ROUTES.LIST`,
    /// `` `${BASE}/x` ``), or the object form's `path`. `None`, with a
    /// warning, when the path can't be evaluated: the routes are left out
    /// rather than mounted on the wrong path.
    fn decorator_paths(&self, file: &Path, d: &Decorator, owner: &str) -> Option<Vec<String>> {
        let Expr::Call(call) = &*d.expr else {
            return Some(Vec::new());
        };
        let Some(arg) = call.args.first() else {
            return Some(Vec::new());
        };
        // The object form, inline or held in a constant (`@Controller(OPTIONS)`),
        // has its `path` evaluated where the object is written.
        let mut holder = None;
        let (eval_file, path_option): (PathBuf, Expr);
        let expr =
            match crate::globalprefix::options_object(self.project, file, &arg.expr, &mut holder) {
                Some((decl_file, o)) => match object_value(o, "path") {
                    Some(path) => {
                        (eval_file, path_option) = (decl_file, path);
                        &path_option
                    }
                    None => return Some(Vec::new()),
                },
                None => {
                    eval_file = file.to_path_buf();
                    crate::constval::unwrap(&arg.expr)
                }
            };
        let paths = crate::constval::strings(self.project, &eval_file, expr);
        if paths.is_none() {
            let text = self
                .project
                .files
                .get(&eval_file)
                .and_then(|f| f.text(expr.span()));
            crate::diag::warn(format!(
                "{owner}: cannot evaluate the path {}; its routes are left out",
                text.as_deref().unwrap_or("argument")
            ));
        }
        paths
    }

    /// The property a `@Query`/`@Param`/`@Headers`/`@Body` decorator reads:
    /// `Ok(None)` for the whole object (no argument, or only pipes),
    /// `Err(source text)` for a name that can't be evaluated.
    fn param_name(&self, file: &Path, d: &Decorator) -> Result<Option<String>, String> {
        let Some(arg) = first_arg(d) else {
            return Ok(None);
        };
        // `@Body(undefined, ValidationPipe)`: pipes without a name.
        if matches!(crate::constval::unwrap(arg), Expr::Ident(i) if i.sym == "undefined") {
            return Ok(None);
        }
        if let Some(name) = crate::constval::string(self.project, file, arg) {
            return Ok(Some(name));
        }
        // A pipe given in place of the name: `@Query(new ValidationPipe())`.
        let pipe = match crate::constval::unwrap(arg) {
            Expr::New(_) => true,
            e @ (Expr::Ident(_) | Expr::Member(_)) => {
                class_name(e).is_some_and(|n| n.ends_with("Pipe"))
                    || crate::constval::dotted_name(e).is_some_and(|n| {
                        matches!(
                            self.project.resolve(file, &n),
                            Some((_, crate::symbols::Symbol::Class(_)))
                        )
                    })
            }
            _ => false,
        };
        if pipe {
            return Ok(None);
        }
        Err(self
            .project
            .files
            .get(file)
            .and_then(|f| f.text(arg.span()))
            .unwrap_or_else(|| "argument".to_string()))
    }

    /// The status a `@HttpCode` or `@Redirect` argument names: a number, a
    /// numeric constant, possibly imported, or an enum member.
    fn status_value(&self, file: &Path, e: &Expr) -> Option<u16> {
        if let Some(crate::symbols::EnumValue::Num(n)) =
            crate::constval::value(self.project, file, e)
        {
            return Some(n as u16);
        }
        let Expr::Member(m) = crate::constval::unwrap(e) else {
            return None;
        };
        match (m.obj.as_ref(), &m.prop) {
            (Expr::Ident(obj), swc_ecma_ast::MemberProp::Ident(prop)) => {
                self.member_status(file, &obj.sym, &prop.sym)
            }
            _ => None,
        }
    }

    /// The file-upload interceptors of `@UseInterceptors(...)` decorators:
    /// `FileInterceptor('cover')`, `FilesInterceptor('photos', 5)`,
    /// `FileFieldsInterceptor([{ name, maxCount }])`, `AnyFilesInterceptor()`,
    /// and `NoFilesInterceptor()`, a multipart body without files.
    fn uploads(&self, file: &Path, decorators: &[Decorator]) -> Vec<Upload> {
        let mut out = Vec::new();
        for d in decorators {
            let Expr::Call(call) = &*d.expr else { continue };
            if decorator_name(d) != "UseInterceptors" {
                continue;
            }
            for arg in &call.args {
                let Expr::Call(c) = crate::constval::unwrap(&arg.expr) else {
                    continue;
                };
                let Callee::Expr(callee) = &c.callee else {
                    continue;
                };
                let Some(dotted) = crate::constval::dotted_name(callee) else {
                    continue;
                };
                // Matched by the name it is exported as (`FileInterceptor as
                // Upload`), and only from Nest's Express platform when imported.
                let kind = match package_origin(self.project, file, &dotted) {
                    Some((package, exported)) if package == "@nestjs/platform-express" => exported,
                    Some(_) => continue,
                    // A local factory of the same name is not Nest's.
                    None if self.project.resolve(file, &dotted).is_some()
                        || self.project.resolve_const(file, &dotted).is_some() =>
                    {
                        continue;
                    }
                    None => dotted.rsplit('.').next().unwrap_or_default().to_string(),
                };
                let arg = |i: usize| c.args.get(i).map(|a| &*a.expr);
                let name = |e: Option<&Expr>| {
                    let e = e?;
                    let name = crate::constval::string(self.project, file, e);
                    if name.is_none() {
                        crate::diag::warn(format!(
                            "cannot evaluate a field name of {kind}(…); the file is left out"
                        ));
                    }
                    name
                };
                let count = |e: Option<&Expr>| match crate::constval::value(self.project, file, e?)?
                {
                    crate::symbols::EnumValue::Num(n) => Some(crate::schema::number_json(n)),
                    crate::symbols::EnumValue::Str(_) => None,
                };
                let field = |name, array, max_count, single| FileField {
                    name,
                    array,
                    max_count,
                    single,
                };
                out.push(match kind.as_str() {
                    "FileInterceptor" => Upload::Fields(
                        name(arg(0))
                            .map(|n| field(n, false, None, true))
                            .into_iter()
                            .collect(),
                    ),
                    "FilesInterceptor" => Upload::Fields(
                        name(arg(0))
                            .map(|n| field(n, true, count(arg(1)), true))
                            .into_iter()
                            .collect(),
                    ),
                    "FileFieldsInterceptor" => {
                        let Some(Expr::Array(fields)) = arg(0).map(crate::constval::unwrap) else {
                            crate::diag::warn(format!(
                                "cannot read the fields of {kind}(…); the files are left out"
                            ));
                            out.push(Upload::Fields(Vec::new()));
                            continue;
                        };
                        Upload::Fields(
                            fields
                                .elems
                                .iter()
                                .flatten()
                                .filter_map(|e| match crate::constval::unwrap(&e.expr) {
                                    Expr::Object(o) => {
                                        let n = name(object_value(o, "name").as_ref())?;
                                        Some(field(
                                            n,
                                            true,
                                            count(object_value(o, "maxCount").as_ref()),
                                            false,
                                        ))
                                    }
                                    _ => None,
                                })
                                .collect(),
                        )
                    }
                    "AnyFilesInterceptor" => Upload::Any,
                    "NoFilesInterceptor" => Upload::Fields(Vec::new()),
                    _ => continue,
                });
            }
        }
        out
    }

    /// The status named by `@HttpCode(<Enum>.<MEMBER>)`: a member of an enum
    /// in the symbol table, or of NestJS's `HttpStatus`, whose declarations are
    /// not parsed unless `@nestjs/common` is in `resolvePackages`.
    fn member_status(&self, file: &Path, enum_name: &str, member: &str) -> Option<u16> {
        if let Some(v) = self
            .project
            .resolve_enum_member_number(file, enum_name, member)
        {
            return Some(v as u16);
        }
        let binding = self.project.symbols.get(file)?.imports.get(enum_name)?;
        if binding.specifier == "@nestjs/common"
            && binding.imported.as_deref() == Some("HttpStatus")
        {
            errors::nest_http_status(member)
        } else {
            None
        }
    }

    /// The query parameters a custom decorator is declared to read, each
    /// renamed by its `nameFrom` option when the decorator sets it.
    fn declared_params(
        &self,
        file: &Path,
        d: &Decorator,
        decorator: &str,
        reads: &DecoratorReads,
    ) -> Vec<RouteParam> {
        let option = |key: &str| -> Result<Option<String>, ()> {
            let Some(arg) = first_arg(d) else {
                return Ok(None);
            };
            let mut holder = None;
            let (decl_file, o) =
                crate::globalprefix::options_object(self.project, file, arg, &mut holder)
                    .ok_or(())?;
            match crate::constval::object_value_exact(o, key)? {
                None => Ok(None),
                Some(v) => crate::constval::string(self.project, &decl_file, &v)
                    .map(Some)
                    .ok_or(()),
            }
        };
        reads
            .query
            .iter()
            .map(|(key, p)| {
                let name = match p.name_from.as_deref().map(|o| (o, option(o))) {
                    None | Some((_, Ok(None))) => key.clone(),
                    Some((_, Ok(Some(name)))) => name,
                    Some((o, Err(()))) => {
                        crate::diag::warn(format!(
                            "cannot evaluate the {o} option of @{decorator}(…); the query parameter {key} keeps its name"
                        ));
                        key.clone()
                    }
                };
                RouteParam {
                    name,
                    location: ParamLocation::Query,
                    required: p.required,
                    schema: Value::Object(p.schema.clone()),
                    description: p.description.clone(),
                }
            })
            .collect()
    }

    fn classify_param(
        &mut self,
        file: &Path,
        p: &Param,
        method_doc: &JsDoc,
    ) -> Option<ParsedParam> {
        // Find the first known decorator on the parameter.
        let mut location: Option<DecoratorKind> = None;
        let mut decorator_arg: Option<String> = None;
        let mut pipes = PipeEffects::default();
        for d in &p.decorators {
            let name = decorator_name(d);
            let kind = match name.as_str() {
                "Param" => DecoratorKind::Param,
                "Query" => DecoratorKind::Query,
                "Body" => DecoratorKind::Body,
                "Headers" => DecoratorKind::Header,
                other => match self.config.decorator_aliases.get(other) {
                    Some(DecoratorAlias::Kind(kind)) => match kind {
                        DecoratorAliasKind::Param => DecoratorKind::Param,
                        DecoratorAliasKind::Query => DecoratorKind::Query,
                        DecoratorAliasKind::Body => DecoratorKind::Body,
                        DecoratorAliasKind::Header => DecoratorKind::Header,
                        DecoratorAliasKind::User | DecoratorAliasKind::Ignore => {
                            return Some(ParsedParam::Ignored);
                        }
                    },
                    Some(DecoratorAlias::Reads(reads)) => {
                        return Some(ParsedParam::Declared(
                            self.declared_params(file, d, other, reads),
                        ));
                    }
                    None => continue,
                },
            };
            location = Some(kind);
            decorator_arg = match self.param_name(file, d) {
                Ok(name) => name,
                Err(text) => {
                    crate::diag::warn(format!(
                        "cannot evaluate the name {text} of @{name}(…); the parameter is left out"
                    ));
                    return Some(ParsedParam::Ignored);
                }
            };
            // A pipe imported under another name (`ParseIntPipe as IntPipe`)
            // is matched by the name it is exported as.
            let pipe_name = |e: &Expr| {
                let name = class_name(e)?;
                match e {
                    Expr::Ident(_) => self
                        .project
                        .import_origin(file, &name)
                        .map(|(_, exported)| exported)
                        .or(Some(name)),
                    _ => Some(name),
                }
            };
            pipes = pipe_effects(
                d,
                decorator_arg.is_some(),
                pipe_name,
                |e| {
                    literal_json(crate::constval::unwrap(e))
                        .or_else(|| {
                            crate::constval::boolean(self.project, file, e).map(Value::Bool)
                        })
                        .or_else(|| {
                            Some(match crate::constval::value(self.project, file, e)? {
                                crate::symbols::EnumValue::Str(s) => Value::String(s),
                                crate::symbols::EnumValue::Num(n) => crate::schema::number_json(n),
                            })
                        })
                },
                // A parse pipe's `{ optional: true }`, inline or held in a constant.
                |e| {
                    let mut holder = None;
                    crate::globalprefix::options_object(self.project, file, e, &mut holder)
                        .and_then(|(decl_file, o)| {
                            crate::constval::boolean(
                                self.project,
                                &decl_file,
                                &object_value(o, "optional")?,
                            )
                        })
                        .unwrap_or(false)
                },
            );
            break;
        }
        let location = location?;
        // The whole header map, or a header OpenAPI ignores as a parameter.
        if let DecoratorKind::Header = location {
            match &decorator_arg {
                None => return Some(ParsedParam::Ignored),
                Some(h) if h.eq_ignore_ascii_case("Authorization") => {
                    return Some(ParsedParam::Authorization {
                        required: !extract_pat(&p.pat).optional,
                    });
                }
                Some(h) if IGNORED_HEADERS.iter().any(|i| h.eq_ignore_ascii_case(i)) => {
                    return Some(ParsedParam::Ignored);
                }
                Some(_) => {}
            }
        }

        let pat_info = extract_pat(&p.pat);
        let body_field = decorator_arg.clone();
        let name = decorator_arg.unwrap_or_else(|| pat_info.name.clone());
        let mut ctx = SchemaCtx {
            project: self.project,
            components: self.components,
            type_env: None,
            inline_generics: false,
            current_owner: None,
            instantiating: Vec::new(),
            passthrough_types: &self.config.passthrough_types,
        };
        let mut schema = pipes.schema.clone().unwrap_or_else(|| {
            pat_info
                .ts_type
                .as_ref()
                .map(|t| wire_schema(ctx.ts_type_to_schema(file, t)))
                .unwrap_or_else(|| json!({}))
        });
        if let Some(default) = &pipes.default
            && pipes.required == Some(false)
            && schema.is_object()
        {
            // OpenAPI 3.0 ignores every sibling of a `$ref`.
            if schema.get("$ref").is_some() {
                schema = json!({ "allOf": [schema.take()] });
            }
            schema["default"] = default.clone();
        }
        let pat_info = PatInfo {
            optional: pipes.required.map_or(pat_info.optional, |r| !r),
            ..pat_info
        };
        let description = method_doc.params.get(&pat_info.name).cloned();
        match location {
            DecoratorKind::Body if body_field.is_some() => {
                Some(ParsedParam::BodyField(BodyField {
                    name,
                    required: !pat_info.optional,
                    schema,
                    description,
                }))
            }
            DecoratorKind::Body => Some(ParsedParam::Body(RequestBody {
                schema,
                required: !pat_info.optional,
                description,
                media_type: JSON,
            })),
            DecoratorKind::Param | DecoratorKind::Query if body_field.is_none() => {
                let location = match location {
                    DecoratorKind::Param => ParamLocation::Path,
                    _ => ParamLocation::Query,
                };
                // `@Query() q: ListQuery`: one parameter per property.
                if let Some((properties, required)) = object_members(&schema, self.components) {
                    return Some(ParsedParam::Routed(
                        properties
                            .into_iter()
                            .map(|(name, mut schema)| {
                                let description = schema
                                    .as_object_mut()
                                    .and_then(|o| o.remove("description"))
                                    .and_then(|d| d.as_str().map(String::from));
                                RouteParam {
                                    required: location == ParamLocation::Path
                                        || required.contains(&name),
                                    name,
                                    location,
                                    schema,
                                    description,
                                }
                            })
                            .collect(),
                    ));
                }
                Some(ParsedParam::Routed(vec![RouteParam {
                    name,
                    location,
                    required: location == ParamLocation::Path || !pat_info.optional,
                    schema,
                    description,
                }]))
            }
            DecoratorKind::Param => Some(ParsedParam::Routed(vec![RouteParam {
                name,
                location: ParamLocation::Path,
                required: true, // path params are always required
                schema,
                description,
            }])),
            DecoratorKind::Query => Some(ParsedParam::Routed(vec![RouteParam {
                name,
                location: ParamLocation::Query,
                required: !pat_info.optional,
                schema,
                description,
            }])),
            DecoratorKind::Header => Some(ParsedParam::Routed(vec![RouteParam {
                name,
                location: ParamLocation::Header,
                required: !pat_info.optional,
                schema,
                description,
            }])),
        }
    }
}

/// What a parameter's pipes (`@Query('page', new DefaultValuePipe(1),
/// ParseIntPipe)`) say about it.
#[derive(Default)]
struct PipeEffects {
    /// The wire type a parse pipe accepts, replacing the declared type.
    schema: Option<Value>,
    /// `DefaultValuePipe`'s value.
    default: Option<Value>,
    /// Whether the pipes decide that the parameter must be sent: `false`
    /// when a missing value reaches a default (or only optional parse
    /// pipes), `true` when a parse pipe rejects it first. `None` leaves it
    /// to the parameter's `?`.
    required: Option<bool>,
}

/// Pipes run in order, so a missing value is only safe if it reaches a
/// `DefaultValuePipe` without first meeting a parse pipe that rejects it.
/// `named`: the first argument is the parameter's name, not a pipe.
fn pipe_effects(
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

/// The class an expression names, by its last segment: `ParseIntPipe` for
/// `ParseIntPipe` or `Common.ParseIntPipe`.
/// Whether a handler returns NestJS's `StreamableFile`, which is sent as raw
/// bytes. A project type of that name is a JSON schema like any other.
fn is_streamable_file(project: &Project, file: &Path, ty: &TsType) -> bool {
    let TsType::TsTypeRef(r) = crate::interceptors::unwrap_async(ty) else {
        return false;
    };
    let name = entity_name(&r.type_name);
    match package_origin(project, file, &name) {
        Some((package, exported)) => {
            package.starts_with("@nestjs/") && exported == "StreamableFile"
        }
        None => name == "StreamableFile" && project.resolve(file, &name).is_none(),
    }
}

/// The package a name (`FileInterceptor`, or `ns.FileInterceptor` through a
/// namespace import) comes from, with its exported name there.
fn package_origin(project: &Project, file: &Path, name: &str) -> Option<(String, String)> {
    match name.rsplit_once('.') {
        Some((ns, member)) => project.namespace_member_origin(file, ns, member),
        None => project.import_origin(file, name),
    }
}

/// `A` or `ns.A`.
fn entity_name(name: &TsEntityName) -> String {
    match name {
        TsEntityName::Ident(i) => i.sym.to_string(),
        TsEntityName::TsQualifiedName(q) => format!("{}.{}", entity_name(&q.left), q.right.sym),
    }
}

fn class_name(expr: &Expr) -> Option<String> {
    crate::constval::dotted_name(expr).map(|n| n.rsplit('.').next().unwrap_or_default().to_string())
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

/// A literal's JSON value.
fn literal_json(expr: &Expr) -> Option<Value> {
    match expr {
        Expr::Lit(Lit::Str(s)) => Some(Value::String(s.value.to_string_lossy().into_owned())),
        Expr::Lit(Lit::Num(n)) => Some(crate::schema::number_json(n.value)),
        Expr::Lit(Lit::Bool(b)) => Some(Value::Bool(b.value)),
        Expr::Unary(u) if u.op == swc_ecma_ast::UnaryOp::Minus => match literal_json(&u.arg)? {
            Value::Number(n) => Some(crate::schema::number_json(-n.as_f64()?)),
            _ => None,
        },
        _ => None,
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
fn add_param(params: &mut Vec<RouteParam>, rp: RouteParam, components: &ComponentSchemas) {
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
const IGNORED_HEADERS: [&str; 3] = ["Accept", "Content-Type", "Authorization"];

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
fn object_members(schema: &Value, components: &ComponentSchemas) -> Option<ObjectMembers> {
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

enum ParsedParam {
    /// One parameter, or one per property of a `@Query()`/`@Param()` object.
    Routed(Vec<RouteParam>),
    /// The query parameters read by a decorator of `decoratorAliases`,
    /// documented after the handler's own.
    Declared(Vec<RouteParam>),
    Body(RequestBody),
    BodyField(BodyField),
    /// `@Headers('Authorization')`, which documents credentials rather than
    /// a parameter.
    Authorization {
        required: bool,
    },
    Ignored,
}

/// A `@Body('field')` parameter: one property of the request body.
struct BodyField {
    name: String,
    required: bool,
    schema: Value,
    description: Option<String>,
}

/// The `multipart/form-data` body of a handler with file-upload interceptors:
/// the JSON `body`'s fields, if any, beside the files.
fn multipart_body(
    body: Option<RequestBody>,
    uploads: &[Upload],
    file_param_required: bool,
    components: &ComponentSchemas,
) -> RequestBody {
    let binary = json!({ "type": "string", "format": "binary" });
    let mut properties = Map::new();
    let mut required = Vec::new();
    let mut any_file = false;
    for upload in uploads {
        match upload {
            Upload::Any => any_file = true,
            Upload::Fields(fields) => {
                for f in fields {
                    let mut schema = binary.clone();
                    if f.array {
                        schema = json!({ "type": "array", "items": schema });
                        if let Some(max) = &f.max_count {
                            schema["maxItems"] = max.clone();
                        }
                    }
                    if f.single && file_param_required {
                        required.push(Value::String(f.name.clone()));
                    }
                    properties.insert(f.name.clone(), schema);
                }
            }
        }
    }
    let files_required = !required.is_empty();
    let (schema, body_required, description) = match body {
        Some(b) => (b.schema, b.required, b.description),
        None => (json!({ "type": "object" }), false, None),
    };
    let inline = schema.get("type") == Some(&json!("object")) && schema.get("$ref").is_none();
    let schema = if inline {
        let mut schema = schema;
        let object = schema.as_object_mut().expect("an object schema");
        if !properties.is_empty() {
            let props = object
                .entry("properties")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(props) = props.as_object_mut() {
                props.extend(properties);
            }
        }
        if files_required {
            let req = object
                .entry("required")
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(req) = req.as_array_mut() {
                req.extend(required);
            }
        }
        // Applies to the fields `properties` doesn't name.
        if any_file {
            // A dictionary body (`Record<string, number>`) keeps its values.
            let files = match object.remove("additionalProperties") {
                Some(values) if values.is_object() => json!({ "anyOf": [values, binary] }),
                _ => binary,
            };
            object.insert("additionalProperties".into(), files);
        }
        schema
    } else {
        let mut files = json!({ "type": "object", "properties": properties });
        if files_required {
            files["required"] = Value::Array(required);
        }
        // `additionalProperties` only spares the fields its own branch names,
        // so the body's fields are named there too, unconstrained.
        let body_fields = any_file
            .then(|| object_members(&schema, components))
            .flatten();
        if let Some((fields, _)) = body_fields {
            for (name, _) in fields {
                files["properties"]
                    .as_object_mut()
                    .expect("an object")
                    .entry(name)
                    .or_insert_with(|| json!({}));
            }
            files["additionalProperties"] = binary;
        }
        if files["properties"].as_object().is_some_and(Map::is_empty)
            && files.get("additionalProperties").is_none()
        {
            schema
        } else {
            json!({ "allOf": [schema, files] })
        }
    };
    RequestBody {
        schema,
        required: body_required || files_required,
        description,
        media_type: MULTIPART,
    }
}

/// The object body assembled from a handler's `@Body('field')` parameters.
fn body_from_fields(fields: Vec<BodyField>) -> RequestBody {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for f in fields {
        let mut schema = f.schema;
        if let Some(d) = &f.description {
            describe(&mut schema, d);
        }
        let name = Value::String(f.name.clone());
        if f.required && !required.contains(&name) {
            required.push(name);
        }
        match properties.get_mut(&f.name) {
            Some(existing) if *existing != schema => {
                *existing = json!({ "allOf": [existing.take(), schema] });
            }
            Some(_) => {}
            None => {
                properties.insert(f.name, schema);
            }
        }
    }
    let any_required = !required.is_empty();
    let mut schema = json!({ "type": "object", "properties": properties });
    if any_required {
        schema["required"] = Value::Array(required);
    }
    RequestBody {
        schema,
        required: any_required,
        description: None,
        media_type: JSON,
    }
}

#[derive(Clone, Copy)]
enum DecoratorKind {
    Param,
    Query,
    Body,
    Header,
}

struct PatInfo {
    name: String,
    optional: bool,
    ts_type: Option<TsType>,
}

fn extract_pat(pat: &Pat) -> PatInfo {
    match pat {
        Pat::Ident(b) => PatInfo {
            name: b.id.sym.to_string(),
            optional: b.id.optional,
            ts_type: b.type_ann.as_ref().map(|t| (*t.type_ann).clone()),
        },
        Pat::Assign(a) => {
            // `foo = default` form
            let mut inner = extract_pat(&a.left);
            inner.optional = true;
            inner
        }
        _ => PatInfo {
            name: "arg".to_string(),
            optional: false,
            ts_type: None,
        },
    }
}

/// Collect interceptor class names from any `@UseInterceptors(...)` decorators
/// in the given list, in source order.
fn collect_interceptors(decorators: &[swc_ecma_ast::Decorator]) -> Vec<String> {
    let mut names = Vec::new();
    for d in decorators {
        if decorator_name(d) == "UseInterceptors" {
            names.extend(interceptor_class_names(d));
        }
    }
    names
}

/// A decorator call's first argument.
pub(crate) fn first_arg(d: &Decorator) -> Option<&Expr> {
    let Expr::Call(call) = &*d.expr else {
        return None;
    };
    Some(&call.args.first()?.expr)
}

/// A decorator call's argument at `index`.
fn nth_arg(d: &Decorator, index: usize) -> Option<&Expr> {
    let Expr::Call(call) = &*d.expr else {
        return None;
    };
    Some(&call.args.get(index)?.expr)
}

/// Whether any decorator in `decorators` has one of the given names.
fn has_any_decorator(decorators: &[Decorator], names: &[String]) -> bool {
    decorators
        .iter()
        .any(|d| names.iter().any(|n| decorator_name(d) == *n))
}

/// Whether a `@UseGuards(...)` decorator lists one of the given guard class
/// names (e.g. `AuthGuard`). Guards may be written as a bare identifier, a
/// `new Guard()`, or a `Guard(...)` factory call.
fn has_use_guards(decorators: &[Decorator], guards: &[String]) -> bool {
    for d in decorators {
        if decorator_name(d) == "UseGuards"
            && let Expr::Call(call) = &*d.expr
        {
            let mut names = Vec::new();
            for arg in &call.args {
                collect_class_idents(&arg.expr, &mut names);
            }
            if names.iter().any(|n| guards.contains(n)) {
                return true;
            }
        }
    }
    false
}

/// Pipe class names applied to a parameter's decorators (`@Param('id', new
/// ParseObjectIdPipe())` → `["ParseObjectIdPipe"]`). The field-name selector
/// (a string/number literal) contributes nothing.
fn param_pipe_names(p: &Param) -> Vec<String> {
    let mut out = Vec::new();
    for d in &p.decorators {
        if let Expr::Call(call) = &*d.expr {
            for arg in &call.args {
                collect_class_idents(&arg.expr, &mut out);
            }
        }
    }
    out
}

/// HTTP status codes thrown directly in a handler body via `throw new
/// <HttpException>(...)`, mapped through `errors::exception_status`. The whole
/// function body is scanned (including nested blocks and closures), so a throw
/// guarded by an `if` is still surfaced; only the handler's own body is read —
/// calls into services are not followed. Sorted and de-duplicated.
fn scanned_throw_statuses(func: &Function) -> Vec<u16> {
    let mut finder = ThrowFinder { codes: Vec::new() };
    func.visit_with(&mut finder);
    finder.codes.sort_unstable();
    finder.codes.dedup();
    finder.codes
}

/// Whether a handler injects the library response without `passthrough`, so
/// NestJS ignores the value it returns.
fn sends_its_own_response(func: &Function) -> bool {
    func.params.iter().flat_map(|p| &p.decorators).any(|d| {
        matches!(decorator_name(d).as_str(), "Res" | "Response")
            && !first_arg(d).is_some_and(|arg| {
                matches!(crate::constval::unwrap(arg), Expr::Object(o)
                    if matches!(object_value(o, "passthrough"),
                        Some(Expr::Lit(swc_ecma_ast::Lit::Bool(b))) if b.value))
            })
    })
}

/// Whether a handler's own body has a `return` with a value; returns in
/// nested functions and classes are theirs.
fn returns_a_value(func: &Function) -> bool {
    let mut finder = ValueReturnFinder { found: false };
    func.body.visit_with(&mut finder);
    finder.found
}

struct ValueReturnFinder {
    found: bool,
}

impl Visit for ValueReturnFinder {
    fn visit_return_stmt(&mut self, n: &swc_ecma_ast::ReturnStmt) {
        self.found |= n.arg.as_deref().is_some_and(|arg| {
            let arg = crate::constval::unwrap(arg);
            !matches!(arg, Expr::Ident(i) if i.sym == "undefined")
                && !matches!(arg, Expr::Unary(u) if u.op == swc_ecma_ast::UnaryOp::Void)
        });
    }
    fn visit_function(&mut self, _: &Function) {}
    fn visit_arrow_expr(&mut self, _: &swc_ecma_ast::ArrowExpr) {}
    fn visit_class(&mut self, _: &swc_ecma_ast::Class) {}
    fn visit_getter_prop(&mut self, _: &swc_ecma_ast::GetterProp) {}
}

struct ThrowFinder {
    codes: Vec<u16>,
}

impl Visit for ThrowFinder {
    fn visit_throw_stmt(&mut self, n: &swc_ecma_ast::ThrowStmt) {
        if let Expr::New(new) = n.arg.as_ref()
            && let Expr::Ident(i) = new.callee.as_ref()
            && let Some(code) = errors::exception_status(i.sym.as_ref())
        {
            self.codes.push(code);
        }
        n.visit_children_with(self);
    }
}

/// Push the class-name identifier(s) referenced by `expr` — a bare `Ident`, a
/// `new X()`, or an `X(...)` call — onto `out`. Literals and other expressions
/// contribute nothing.
fn collect_class_idents(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Ident(i) => out.push(i.sym.to_string()),
        Expr::New(n) => {
            if let Expr::Ident(i) = &*n.callee {
                out.push(i.sym.to_string());
            }
        }
        Expr::Call(c) => {
            if let Callee::Expr(e) = &c.callee
                && let Expr::Ident(i) = &**e
            {
                out.push(i.sym.to_string());
            }
        }
        _ => {}
    }
}

/// The handler's parameters as they apply to one concrete `path`. A handler
/// serving several paths (`@Get([':id', 'all'])`) declares the union of their
/// parameters, so a path parameter absent from this path is dropped; a
/// templated segment the handler never binds (e.g. read through a whole-object
/// `@Param()`) is declared as a plain string, since OpenAPI requires every
/// template to have one.
fn params_for_path(params: &[RouteParam], path: &str) -> Vec<RouteParam> {
    let templated: Vec<&str> = path
        .split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
        .collect();
    let mut out: Vec<RouteParam> = params
        .iter()
        .filter(|p| p.location != ParamLocation::Path || templated.contains(&p.name.as_str()))
        .cloned()
        .collect();
    for name in templated {
        if !out
            .iter()
            .any(|p| p.location == ParamLocation::Path && p.name == name)
        {
            out.push(RouteParam {
                name: name.to_string(),
                location: ParamLocation::Path,
                required: true,
                schema: json!({ "type": "string" }),
                description: None,
            });
        }
    }
    out
}

/// The name an anonymous `export default class` controller goes by, from its
/// file: `items.controller.ts` gives `ItemsController`.
fn anonymous_class_name(file: &Path) -> String {
    let stem = file
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.split('.').next())
        .unwrap_or("Default");
    let pascal: String = stem
        .split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars
                .next()
                .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default()
        })
        .collect();
    format!("{pascal}Controller")
}

pub(crate) fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> &'a str {
    if s.len() >= suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix) {
        &s[..s.len() - suffix.len()]
    } else {
        s
    }
}

/// The Express-style route path a prefix, controller path and method path
/// join into.
fn join_paths(prefix: Option<&str>, base: &str, sub: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(p) = prefix {
        out.push_str(&normalize_segment(p));
    }
    out.push_str(&normalize_segment(base));
    if let Some(s) = sub {
        out.push_str(&normalize_segment(s));
    }
    out
}

/// One OpenAPI path an Express route path stands for, with the `pattern` of
/// each constrained parameter.
#[derive(Clone, PartialEq)]
struct ConcretePath {
    path: String,
    patterns: Vec<(String, String)>,
}

/// The OpenAPI paths an Express route path matches. An optional parameter
/// (`:id?`, or Express 5's `{/:id}`) gives the path with and without it, and
/// a constraint (`:id(\\d+)`) becomes the parameter's `pattern`.
fn concrete_paths(express: &str) -> Vec<ConcretePath> {
    expand_groups(express)
        .iter()
        .flat_map(|p| expand_optional_params(p))
        .map(|(path, patterns)| {
            // Joining `/users` and `{/:id}` leaves `/users//:id` once expanded.
            let mut path = path;
            while path.contains("//") {
                path = path.replace("//", "/");
            }
            ConcretePath {
                path: if path.is_empty() {
                    "/".to_string()
                } else {
                    openapi_params(&path)
                },
                patterns,
            }
        })
        .fold(Vec::new(), |mut out, p| {
            if !out.contains(&p) {
                out.push(p);
            }
            out
        })
}

/// Express 5 optional groups: `/users{/:id}` is `/users/:id` and `/users`.
fn expand_groups(path: &str) -> Vec<String> {
    let Some((open, close)) = optional_group(path) else {
        return vec![path.to_string()];
    };
    let (head, inner) = (&path[..open], &path[open + 1..close]);
    expand_groups(&path[close + 1..])
        .into_iter()
        .flat_map(|rest| [format!("{head}{inner}{rest}"), format!("{head}{rest}")])
        .collect()
}

/// The byte positions of the first `{` and its `}` that delimit an optional
/// group: braces inside a parameter's `(regex)`, or escaped, are part of it.
fn optional_group(path: &str) -> Option<(usize, usize)> {
    let (mut depth, mut escaped, mut open) = (0usize, false, None);
    for (i, c) in path.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '{' if depth == 0 && open.is_none() => open = Some(i),
            '}' if depth == 0 => {
                if let Some(open) = open {
                    return Some((open, i));
                }
            }
            _ => {}
        }
    }
    None
}

/// Express 4 parameters: `:id?` is optional, `:id(\\d+)` constrained. Every
/// variant has plain `:name` parameters, paired with the patterns it binds.
fn expand_optional_params(path: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut variants: Vec<(String, Vec<(String, String)>)> = vec![(String::new(), Vec::new())];
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        if c != ':' {
            for (p, _) in &mut variants {
                p.push(c);
            }
            continue;
        }
        let mut name = String::new();
        while let Some(&next) = chars.peek()
            && (next.is_ascii_alphanumeric() || next == '_')
        {
            name.push(next);
            chars.next();
        }
        let mut pattern = None;
        if chars.peek() == Some(&'(') {
            chars.next();
            let (mut regex, mut depth, mut escaped) = (String::new(), 1, false);
            for next in chars.by_ref() {
                match next {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
                regex.push(next);
            }
            pattern = Some(format!("^(?:{regex})$"));
        }
        let optional = chars.peek() == Some(&'?') && chars.next().is_some();
        let mut with: Vec<_> = variants.clone();
        for (p, patterns) in &mut with {
            p.push(':');
            p.push_str(&name);
            if let Some(pattern) = &pattern {
                patterns.push((name.clone(), pattern.clone()));
            }
        }
        if optional {
            // The separator before an omitted parameter goes with it:
            // `/:id?` and `:file.:ext?`.
            for (p, _) in &mut variants {
                if p.ends_with(['/', '.']) {
                    p.pop();
                }
            }
            with.extend(variants);
        }
        variants = with;
    }
    variants
}

/// `params` with each constrained path parameter's `pattern` set.
fn with_patterns(mut params: Vec<RouteParam>, patterns: &[(String, String)]) -> Vec<RouteParam> {
    for p in &mut params {
        if p.location == ParamLocation::Path
            && let Some((_, pattern)) = patterns.iter().find(|(name, _)| *name == p.name)
            && p.schema.is_object()
        {
            // OpenAPI 3.0 ignores every sibling of a `$ref`.
            if p.schema.get("$ref").is_some() {
                p.schema = json!({ "allOf": [p.schema.take()] });
            }
            p.schema["pattern"] = Value::String(pattern.clone());
        }
    }
    params
}

/// Convert Express-style `:param` placeholders to OpenAPI `{param}`, wherever
/// they appear in a segment (`/files/:name.:ext` → `/files/{name}.{ext}`).
pub(crate) fn openapi_params(path: &str) -> String {
    let mut formatted = String::with_capacity(path.len());
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        if c == ':' {
            let mut name = String::new();
            while let Some(&next) = chars.peek() {
                if next.is_ascii_alphanumeric() || next == '_' {
                    name.push(next);
                    chars.next();
                } else {
                    break;
                }
            }
            formatted.push('{');
            formatted.push_str(&name);
            formatted.push('}');
        } else {
            formatted.push(c);
        }
    }
    formatted
}

/// Whether an OpenAPI path matches a `@route-mapping` key. The key names a
/// trailing portion of the path (usually the last segment, e.g. `chapters`, but
/// possibly several, e.g. `chapters/start`); it matches when the path equals it
/// or ends with `/<suffix>`. Leading/trailing slashes on the key are ignored.
fn path_matches_suffix(path: &str, suffix: &str) -> bool {
    let suffix = suffix.trim_matches('/');
    if suffix.is_empty() {
        return false;
    }
    let path = path.trim_end_matches('/');
    path == suffix || path.ends_with(&format!("/{suffix}"))
}

/// Warn about paths that differ only in their parameter names
/// (`/users/{id}` and `/users/{slug}`): OpenAPI forbids them, as the router
/// can't tell them apart either.
fn warn_param_name_conflicts<'a>(paths: impl Iterator<Item = &'a String>) {
    let mut by_template: IndexMap<String, Vec<&str>> = IndexMap::new();
    for path in paths {
        let mut template = String::with_capacity(path.len());
        let mut in_param = false;
        for c in path.chars() {
            match c {
                '{' => in_param = true,
                '}' => {
                    in_param = false;
                    template.push_str("{}");
                }
                _ if !in_param => template.push(c),
                _ => {}
            }
        }
        by_template.entry(template).or_default().push(path);
    }
    for mut group in by_template.into_values().filter(|g| g.len() > 1) {
        group.sort_unstable();
        crate::diag::warn(format!(
            "paths {} differ only in parameter names, which OpenAPI forbids",
            group.join(" and ")
        ));
    }
}

/// A property's static name, numbers spelled as JavaScript keys them; a
/// computed key counts when it is a literal (`['list']`, `[1]`). Empty
/// otherwise.
pub(crate) fn prop_name_text(key: &PropName) -> String {
    match key {
        PropName::Ident(i) => i.sym.to_string(),
        PropName::Str(s) => s.value.to_string_lossy().into_owned(),
        PropName::Num(n) => n.value.to_string(),
        PropName::Computed(c) => match crate::constval::unwrap(&c.expr) {
            Expr::Lit(Lit::Str(s)) => s.value.to_string_lossy().into_owned(),
            Expr::Lit(Lit::Num(n)) => n.value.to_string(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

fn normalize_segment(s: &str) -> String {
    let s = s.trim().trim_matches('/');
    if s.is_empty() {
        "".to_string()
    } else {
        format!("/{}", s)
    }
}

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
fn bodiless(code: u16) -> bool {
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

// Avoid dead-code warning on TsTypeRef helper used elsewhere.
#[allow(dead_code)]
fn _silence_unused(_: &TsEntityName, _: &TsTypeRef) {}

#[cfg(test)]
mod tests;
