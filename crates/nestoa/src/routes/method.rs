//! The extraction of one handler method into its routes.

use std::collections::BTreeMap;
use std::path::Path;

use swc_ecma_ast::Decorator;

use crate::config::AuthScope;
use crate::errors;
use crate::globalprefix::versions;
use crate::jsdoc::JsDoc;
use crate::schema::decorator_name;

use super::decorators::{
    collect_interceptors, first_arg, has_any_decorator, has_use_guards, nth_arg, param_pipe_names,
};
use super::document::bodiless;
use super::handler_body::scanned_throw_statuses;
use super::paths::{
    ConcretePath, concrete_paths, join_paths, normalize_segment, params_for_path, prop_name_text,
    with_patterns,
};
use super::request::HandlerRequest;
use super::{AuthRequirement, ClassCtx, Extractor, HttpMethod, Route, VerbDecorator};

impl<'a> Extractor<'a> {
    /// The routes of one handler method of a controller, declared in `file`
    /// (the controller's, or a base class's).
    pub(super) fn extract_method(
        &mut self,
        file: &Path,
        m: &swc_ecma_ast::ClassMethod,
        class: &ClassCtx,
        out: &mut Vec<Route>,
    ) {
        let Some(decorators) = self.method_decorators(file, m) else {
            return;
        };
        let handler = format!("{}.{}", class.name, prop_name_text(&m.key));
        let Some(full_paths) = self.route_paths(file, m, class, &decorators, &handler) else {
            return;
        };
        let mut interceptor_names = class.interceptors.clone();
        interceptor_names.extend(collect_interceptors(&m.function.decorators));
        let method_doc = self
            .project
            .files
            .get(file)
            .and_then(|f| f.docs.jsdoc(m.span.lo))
            .unwrap_or_default();
        let request = self.handler_request(file, m, class, &method_doc, &interceptor_names);
        let response = self.handler_response(file, m, &decorators, &interceptor_names, &method_doc);
        let status_code = decorators.status_code();
        let signals = self.method_signals(m, class, &request, &method_doc);

        // Per-path response is filled in below: an interceptor may override
        // it for only some of the route's sibling paths (e.g. a signing
        // interceptor that rewrites the body solely on the `/signed` variant).
        let template = Route {
            method: HttpMethod::Get,
            path: String::new(),
            summary: method_doc.summary.clone(),
            description: method_doc.description.clone(),
            deprecated: method_doc.deprecated,
            parameters: request.params,
            request_body: request.body,
            response: None,
            response_media_type: response.media_type.clone(),
            status_code,
            redirect: decorators.redirect_code.is_some(),
            security: signals.security,
            tags: vec![class.tag.to_string()],
            errors: BTreeMap::new(),
            catch_all: matches!(decorators.verb, VerbDecorator::All),
            handler,
            file: file.to_path_buf(),
        };
        let mut undocumented_body = false;
        for (method, concrete) in &full_paths {
            let method = *method;
            let full_path = concrete.path.clone();
            let (response_body, response_media_type) =
                response.for_path(self.config, &interceptor_names, &decorators, &full_path);
            undocumented_body |= response.untyped_return
                && response_body.is_none()
                && method != HttpMethod::Head
                && !bodiless(status_code);
            let route_errors = errors::compute(
                &signals.for_path(method, &full_path),
                &self.config.error_responses,
            );
            out.push(Route {
                method,
                parameters: with_patterns(
                    params_for_path(&template.parameters, &full_path),
                    &concrete.patterns,
                ),
                path: full_path,
                response: response_body,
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

    /// What the handler's own decorators say about its route and success
    /// response, or `None` when it has no verb decorator.
    fn method_decorators<'m>(
        &self,
        file: &Path,
        m: &'m swc_ecma_ast::ClassMethod,
    ) -> Option<MethodDecorators<'m>> {
        // Decorators apply bottom-up, so with several verb decorators the
        // topmost one is applied last and is the one NestJS registers.
        let mut http: Option<(VerbDecorator, &Decorator)> = None;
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
        let (verb, verb_decorator) = http?;
        // `@Sse` marks an event stream even under another verb decorator.
        let sse = m
            .function
            .decorators
            .iter()
            .any(|d| decorator_name(d) == "Sse");
        Some(MethodDecorators {
            verb,
            verb_decorator,
            http_code,
            redirect_code,
            content_type,
            sse,
        })
    }

    /// The method and concrete path of every route of the handler, or `None`
    /// when its paths or its `@Version` can't be read.
    fn route_paths(
        &self,
        file: &Path,
        m: &swc_ecma_ast::ClassMethod,
        class: &ClassCtx,
        decorators: &MethodDecorators,
        handler: &str,
    ) -> Option<Vec<(HttpMethod, ConcretePath)>> {
        let sub_paths = self.decorator_paths(file, decorators.verb_decorator, handler)?;
        // A controller and/or a route may declare multiple paths; the
        // effective routes are the cross product. A route with no path
        // argument contributes a single `None` sub-path.
        let sub_opts: Vec<Option<&str>> = if sub_paths.is_empty() {
            vec![None]
        } else {
            sub_paths.iter().map(|s| Some(s.as_str())).collect()
        };
        let segments = self.version_segments(file, m, class, handler)?;
        let mut full_paths: Vec<(HttpMethod, ConcretePath)> = Vec::new();
        for &method in decorators.verb.methods() {
            for segment in &segments {
                for base in class.base_paths {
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
        Some(full_paths)
    }

    /// With URI versioning, each version the handler answers adds a
    /// segment after the global prefix (`/api/v2/items`). `None` when its
    /// `@Version` can't be read.
    fn version_segments(
        &self,
        file: &Path,
        m: &swc_ecma_ast::ClassMethod,
        class: &ClassCtx,
        handler: &str,
    ) -> Option<Vec<String>> {
        let segments = match &self.bootstrap.versioning {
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
                            return None;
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
        Some(segments)
    }

    /// The path-independent signals of the handler's error responses, and
    /// its security requirement.
    fn method_signals<'d>(
        &self,
        m: &swc_ecma_ast::ClassMethod,
        class: &ClassCtx,
        request: &HandlerRequest,
        method_doc: &'d JsDoc,
    ) -> MethodSignals<'d> {
        // The auth opt-out and role decorators apply if present on either the
        // method or its controller; `auth_active` follows the configured
        // scope. Pipe names come from every parameter's decorators.
        let er = &self.config.error_responses;
        let opted_out =
            class.opted_out || has_any_decorator(&m.function.decorators, &er.auth_opt_out);
        let has_roles =
            class.has_roles || has_any_decorator(&m.function.decorators, &er.role_decorators);
        let auth_active = match er.auth {
            AuthScope::Global => true,
            AuthScope::PerController => {
                class.guarded || has_use_guards(&m.function.decorators, &er.auth_guards)
            }
            AuthScope::None => false,
        };
        let security = match request.reads_authorization {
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
        MethodSignals {
            auth_active,
            opted_out,
            has_roles,
            has_body: request.has_body,
            pipe_names,
            throws: &method_doc.throws,
            scanned_throws,
            security,
        }
    }
}

/// What a handler's own decorators say about its route and success response.
pub(super) struct MethodDecorators<'m> {
    verb: VerbDecorator,
    /// The verb decorator NestJS registers, which declares the sub-paths.
    verb_decorator: &'m Decorator,
    http_code: Option<u16>,
    pub(super) redirect_code: Option<u16>,
    /// From `@Header('Content-Type', ...)`.
    pub(super) content_type: Option<String>,
    pub(super) sse: bool,
}

impl MethodDecorators<'_> {
    fn status_code(&self) -> u16 {
        // Nest writes an event stream's head with 200, whatever `@HttpCode` says.
        self.redirect_code
            .or(self.sse.then_some(200))
            .or(self.http_code)
            .unwrap_or(self.verb.default_status())
    }
}

/// Error-response signals of a handler, before its paths are known.
struct MethodSignals<'d> {
    auth_active: bool,
    opted_out: bool,
    has_roles: bool,
    has_body: bool,
    pipe_names: Vec<String>,
    throws: &'d [(u16, Option<String>)],
    scanned_throws: Vec<u16>,
    security: AuthRequirement,
}

impl MethodSignals<'_> {
    fn for_path<'p>(&'p self, method: HttpMethod, path: &'p str) -> errors::RouteSignals<'p> {
        errors::RouteSignals {
            auth_active: self.auth_active,
            auth_opted_out: self.opted_out,
            has_roles: self.has_roles,
            has_body: self.has_body,
            pipes: &self.pipe_names,
            throws: self.throws,
            scanned_throws: &self.scanned_throws,
            method: method.as_lower(),
            path,
        }
    }
}
