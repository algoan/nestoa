//! File uploads and the multipart bodies they make.

use std::path::Path;

use serde_json::{Map, Value, json};
use swc_ecma_ast::{Callee, Decorator, Expr, TsType};

use crate::constval::object_value;
use crate::schema::{ComponentSchemas, decorator_name, describe};
use crate::symbols::Project;

use super::decorators::entity_name;
use super::param_merge::object_members;
use super::{Extractor, JSON, MULTIPART, RequestBody};

/// What a file-upload interceptor (`FileInterceptor('cover')`) reads from a
/// multipart body.
#[derive(Clone)]
pub(super) enum Upload {
    Fields(Vec<FileField>),
    /// `AnyFilesInterceptor`: files under any field name.
    Any,
}

#[derive(Clone)]
pub(super) struct FileField {
    name: String,
    array: bool,
    max_count: Option<Value>,
    /// The single field of a `FileInterceptor`/`FilesInterceptor`, which a
    /// non-optional `@UploadedFile()`/`@UploadedFiles()` parameter requires.
    single: bool,
}

impl<'a> Extractor<'a> {
    /// The file-upload interceptors of `@UseInterceptors(...)` decorators:
    /// `FileInterceptor('cover')`, `FilesInterceptor('photos', 5)`,
    /// `FileFieldsInterceptor([{ name, maxCount }])`, `AnyFilesInterceptor()`,
    /// and `NoFilesInterceptor()`, a multipart body without files.
    pub(super) fn uploads(&self, file: &Path, decorators: &[Decorator]) -> Vec<Upload> {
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
}

/// The class an expression names, by its last segment: `ParseIntPipe` for
/// `ParseIntPipe` or `Common.ParseIntPipe`.
/// Whether a handler returns NestJS's `StreamableFile`, which is sent as raw
/// bytes. A project type of that name is a JSON schema like any other.
pub(super) fn is_streamable_file(project: &Project, file: &Path, ty: &TsType) -> bool {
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

/// A `@Body('field')` parameter: one property of the request body.
pub(super) struct BodyField {
    pub(super) name: String,
    pub(super) required: bool,
    pub(super) schema: Value,
    pub(super) description: Option<String>,
}

/// The `multipart/form-data` body of a handler with file-upload interceptors:
/// the JSON `body`'s fields, if any, beside the files.
pub(super) fn multipart_body(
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
pub(super) fn body_from_fields(fields: Vec<BodyField>) -> RequestBody {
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
