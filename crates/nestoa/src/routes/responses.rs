//! The success response of a handler method.

use std::path::Path;

use serde_json::{Value, json};

use crate::config::Config;
use crate::interceptors::{Rewrite, response_override, rewrite_response};
use crate::jsdoc::JsDoc;
use crate::schema::{SchemaCtx, is_never_schema};

use super::handler_body::{returns_a_value, sends_its_own_response};
use super::method::MethodDecorators;
use super::paths::path_matches_suffix;
use super::uploads::is_streamable_file;
use super::{Extractor, JSON};

/// The success response of a handler, before an interceptor or a
/// `@route-mapping` overrides it on some of its paths.
pub(super) struct HandlerResponse {
    value: Option<Value>,
    pub(super) media_type: String,
    /// A handler returning a value its signature doesn't type.
    pub(super) untyped_return: bool,
    /// `@route-mapping`: a schema per trailing path suffix.
    route_mapping: Vec<(String, Value)>,
}

impl HandlerResponse {
    /// The response body and its media type on the route at `path`.
    pub(super) fn for_path(
        &self,
        config: &Config,
        interceptor_names: &[String],
        decorators: &MethodDecorators,
        path: &str,
    ) -> (Option<Value>, String) {
        // A `@route-mapping` match is the most specific author intent, so
        // it wins over an interceptor override or the declared return type.
        let overridden = self
            .route_mapping
            .iter()
            .find(|(suffix, _)| path_matches_suffix(path, suffix))
            .map(|(_, schema)| schema.clone())
            .or_else(|| response_override(config, interceptor_names, path));
        // An overriding schema is a JSON payload, not the file or stream.
        let media_type = match &overridden {
            Some(_) => decorators
                .content_type
                .clone()
                .unwrap_or_else(|| JSON.to_string()),
            None => self.media_type.clone(),
        };
        // `void`, `undefined` or `never`, whichever source gave it: no body.
        let response = overridden
            .or_else(|| self.value.clone())
            .filter(|s| !s.is_null() && !is_never_schema(s))
            .filter(|_| decorators.redirect_code.is_none());
        (response, media_type)
    }
}

impl<'a> Extractor<'a> {
    /// The success response of the handler `m`, and the schemas of its
    /// `@route-mapping`.
    pub(super) fn handler_response(
        &mut self,
        file: &Path,
        m: &swc_ecma_ast::ClassMethod,
        decorators: &MethodDecorators,
        interceptor_names: &[String],
        method_doc: &JsDoc,
    ) -> HandlerResponse {
        // Response type. An interceptor may reshape the wire response (e.g.
        // pagination); when it does, the rewritten schema replaces the
        // declared return type — and we skip lowering the declared type at
        // all so its now-unreferenced components don't leak into the doc.
        let (value, media_type, untyped_return) = if decorators.redirect_code.is_some() {
            (None, JSON.to_string(), false)
        } else if decorators.sse {
            (
                Some(json!({ "type": "string" })),
                "text/event-stream".to_string(),
                false,
            )
        } else {
            self.returned_response(file, m, decorators, interceptor_names)
        };
        HandlerResponse {
            value,
            media_type,
            untyped_return,
            route_mapping: self.route_mapping(file, method_doc),
        }
    }

    /// The schema and media type of what the handler returns, rewritten by
    /// its interceptors, and whether it returns a value its signature
    /// doesn't type.
    fn returned_response(
        &mut self,
        file: &Path,
        m: &swc_ecma_ast::ClassMethod,
        decorators: &MethodDecorators,
        interceptor_names: &[String],
    ) -> (Option<Value>, String, bool) {
        let content_type = &decorators.content_type;
        let declared_return = m.function.return_type.as_ref().map(|r| &*r.type_ann);
        let project = self.project;
        let rewritten = if interceptor_names.is_empty() {
            None
        } else {
            rewrite_response(
                self.project,
                self.config,
                file,
                declared_return,
                interceptor_names,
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
                false,
            )
        };
        let json_type = || content_type.clone().unwrap_or_else(|| JSON.to_string());
        match rewritten {
            Some(Rewrite::Schema(schema)) => (Some(schema), json_type(), false),
            Some(Rewrite::File) => binary(),
            Some(Rewrite::Empty) => (None, json_type(), false),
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
                let untyped_return = declared_return.is_none()
                    && !sends_its_own_response(&m.function)
                    && returns_a_value(&m.function);
                (response, json_type(), untyped_return)
            }
        }
    }

    /// `@route-mapping` lets one method serving several paths return a
    /// distinct schema per path, keyed by a trailing path suffix. Resolve
    /// each mapped type once (resolution registers components), then match
    /// it against each concrete path in `HandlerResponse::for_path`.
    fn route_mapping(&mut self, file: &Path, method_doc: &JsDoc) -> Vec<(String, Value)> {
        if method_doc.route_mapping.is_empty() {
            return Vec::new();
        }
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
            .map(|(suffix, type_name)| (suffix.clone(), ctx.named_type_to_schema(file, type_name)))
            .collect()
    }
}
