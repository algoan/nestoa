//! What a handler method reads from the request: its parameters and body.

use std::path::Path;

use crate::interceptors::request_body_transform;
use crate::jsdoc::JsDoc;
use crate::schema::decorator_name;

use super::param_merge::add_param;
use super::params::{ParsedParam, extract_pat};
use super::uploads::{BodyField, body_from_fields, multipart_body};
use super::{ClassCtx, Extractor, RequestBody, RouteParam};

/// The parameters and request body of a handler method.
pub(super) struct HandlerRequest {
    pub(super) params: Vec<RouteParam>,
    pub(super) body: Option<RequestBody>,
    /// A `@Body` parameter, files aside.
    pub(super) has_body: bool,
    /// `@Headers('Authorization')`: `Some(required)`.
    pub(super) reads_authorization: Option<bool>,
}

impl<'a> Extractor<'a> {
    /// The parameters and request body of the handler `m`, with the body
    /// reshaped by its interceptors and merged with its uploads.
    pub(super) fn handler_request(
        &mut self,
        file: &Path,
        m: &swc_ecma_ast::ClassMethod,
        class: &ClassCtx,
        method_doc: &JsDoc,
        interceptor_names: &[String],
    ) -> HandlerRequest {
        let mut params: Vec<RouteParam> = Vec::new();
        let mut declared: Vec<RouteParam> = Vec::new();
        let mut request_body: Option<RequestBody> = None;
        let mut body_fields: Vec<BodyField> = Vec::new();
        let mut reads_authorization: Option<bool> = None;
        let mut file_param_required = false;
        for p in &m.function.params {
            if p.decorators
                .iter()
                .any(|d| matches!(decorator_name(d).as_str(), "UploadedFile" | "UploadedFiles"))
            {
                file_param_required |= !extract_pat(&p.pat).optional;
            }
            if let Some(parsed) = self.classify_param(file, p, method_doc) {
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
            request_body_transform(self.config, interceptor_names, body);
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
        HandlerRequest {
            params,
            body: request_body,
            has_body,
            reads_authorization,
        }
    }
}
