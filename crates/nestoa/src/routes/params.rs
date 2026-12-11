//! The parameters a handler declares through its decorators.

use std::path::Path;

use serde_json::{Value, json};
use swc_ecma_ast::{Decorator, Expr, Param, Pat, TsType};

use crate::config::{DecoratorAlias, DecoratorAliasKind, DecoratorReads};
use crate::constval::object_value;
use crate::jsdoc::JsDoc;
use crate::schema::{SchemaCtx, decorator_name, wire_schema};

use super::decorators::{class_name, first_arg, literal_json};
use super::param_merge::{IGNORED_HEADERS, PipeEffects, object_members, pipe_effects};
use super::uploads::BodyField;
use super::{Extractor, JSON, ParamLocation, RequestBody, RouteParam};

impl<'a> Extractor<'a> {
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

    pub(super) fn classify_param(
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

pub(super) enum ParsedParam {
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

#[derive(Clone, Copy)]
enum DecoratorKind {
    Param,
    Query,
    Body,
    Header,
}

pub(super) struct PatInfo {
    name: String,
    pub(super) optional: bool,
    ts_type: Option<TsType>,
}

pub(super) fn extract_pat(pat: &Pat) -> PatInfo {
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
