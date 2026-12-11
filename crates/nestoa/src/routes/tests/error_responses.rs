//! Tests of error responses and the error body component.

use super::*;

#[test]
fn error_responses_are_emitted_per_route_and_share_error_component() {
    let controller = r#"
        import { CreateDto } from './create.dto';

        @Controller('items')
        export class ItemsController {
            @Get(':id')
            @Roles({ roles: ['reader'] })
            public async findOne(@Param('id', new ParseObjectIdPipe()) id: string): Promise<string> {}

            @Post()
            @Unprotected()
            public async create(@Body() dto: CreateDto): Promise<string> {}

            @Get(':id/reviews')
            @Roles({ roles: ['reader'] })
            public async reviews(@Param('id', new ParseObjectIdPipe()) id: string): Promise<string> {
                if (disabled) {
                    throw new UnprocessableEntityException('product disabled');
                }
                return '';
            }
        }
    "#;
    let dto = "export interface CreateDto { name: string; }";
    let (routes, components) = extract_from(
        "errors-e2e",
        &[("items.controller.ts", controller), ("create.dto.ts", dto)],
        "items.controller.ts",
    );

    let get = routes.iter().find(|r| r.method == HttpMethod::Get).unwrap();
    // Global auth (401) + @Roles (403) + ParseObjectIdPipe (404). No body → no 400.
    assert_eq!(
        get.errors.keys().copied().collect::<Vec<_>>(),
        vec![401, 403, 404]
    );

    let post = routes
        .iter()
        .find(|r| r.method == HttpMethod::Post)
        .unwrap();
    // @Unprotected suppresses 401; no @Roles; a @Body DTO yields 400.
    assert_eq!(post.errors.keys().copied().collect::<Vec<_>>(), vec![400]);

    // The reviews route throws UnprocessableEntityException in its body → 422
    // is detected on top of auth (401), role (403), and pipe (404).
    let reviews = routes
        .iter()
        .find(|r| r.path.ends_with("/reviews"))
        .unwrap();
    assert_eq!(
        reviews.errors.keys().copied().collect::<Vec<_>>(),
        vec![401, 403, 404, 422]
    );

    // The shared Error component is registered and referenced.
    let doc = to_openapi(&crate::config::Config::default(), &routes, components);
    assert_eq!(
        doc["components"]["schemas"]["Error"]["properties"]["code"]["type"],
        "string"
    );
    let get_404 = &doc["paths"]["/items/{id}"]["get"]["responses"]["404"]["content"]["application/json"]
        ["schema"]["$ref"];
    assert_eq!(get_404, "#/components/schemas/Error");
}

#[test]
fn the_error_component_gives_way_to_a_project_error() {
    let doc = document(
        "error-clash",
        r#"
        export class Error { title: string; }
        @Controller('books')
        export class BooksController {
            @Get() list(): Error { return null as any; }
        }
        "#,
    );
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        schemas["Error"]["properties"]["title"],
        json!({"type": "string"})
    );
    assert_eq!(
        schemas["HttpError"]["properties"]["code"],
        json!({"type": "string"})
    );
    assert_eq!(
        doc["paths"]["/books"]["get"]["responses"]["401"]["content"]["application/json"]["schema"],
        json!({"$ref": "#/components/schemas/HttpError"})
    );
}

const ERROR_BODY_CONTROLLER: &str = r#"
    @Controller('books')
    export class BooksController {
        @Get(':id') findOne(@Param('id') id: string): string { return id; }
        @Get('public') @Unprotected() list(): string[] { return []; }
    }
"#;

fn error_body_document(name: &str, files: &[(&str, &str)], schema: Value) -> Value {
    crate::diag::take_warnings();
    let config: Config =
        serde_json::from_value(json!({ "errorResponses": { "schema": schema } })).unwrap();
    let mut all = vec![("books.controller.ts", ERROR_BODY_CONTROLLER)];
    all.extend_from_slice(files);
    let entries: Vec<&str> = all
        .iter()
        .map(|(rel, _)| *rel)
        .filter(|rel| !rel.starts_with("libs/"))
        .collect();
    let (routes, components) = extract_with(name, &all, &entries, config.clone());
    to_openapi(&config, &routes, components)
}

fn error_ref(doc: &Value) -> &Value {
    &doc["paths"]["/books/{id}"]["get"]["responses"]["401"]["content"]["application/json"]["schema"]
}

#[test]
fn an_error_body_naming_a_void_alias_is_no_null_schema() {
    let doc = error_body_document(
        "error-body-void",
        &[("no-body.ts", "export type NoBody = void;")],
        json!("NoBody"),
    );
    assert_eq!(error_ref(&doc), &json!({}));
    assert!(doc["components"]["schemas"].get("NoBody").is_none());
}

#[test]
fn error_responses_reference_the_named_project_type() {
    let error = r#"
        /** Body sent by the global exception filter */
        export interface HttpError { code: string; message: string; status: number; }
    "#;
    for (name, rel) in [
        ("error-body-entry", "http-error.ts"),
        ("error-body-imported", "libs/http-error.ts"),
    ] {
        let doc = error_body_document(name, &[(rel, error)], json!("HttpError"));
        assert!(crate::diag::take_warnings().is_empty(), "{rel}");
        assert_eq!(
            error_ref(&doc),
            &json!({"$ref": "#/components/schemas/HttpError"}),
            "{rel}"
        );
        let schemas = &doc["components"]["schemas"];
        assert_eq!(
            schemas["HttpError"]["properties"]["status"],
            json!({"type": "number"}),
            "{rel}"
        );
        assert!(schemas.get("Error").is_none(), "{rel}: {schemas}");
    }
}

#[test]
fn an_unknown_or_ambiguous_error_type_keeps_the_built_in_body() {
    let error = "export interface HttpError { code: string; }";
    for (name, files) in [
        ("error-body-missing", vec![]),
        (
            "error-body-ambiguous",
            vec![("a/http-error.ts", error), ("b/http-error.ts", error)],
        ),
    ] {
        let doc = error_body_document(name, &files, json!("HttpError"));
        let warnings = crate::diag::take_warnings();
        assert_eq!(warnings.len(), 1, "{name}: {warnings:?}");
        assert!(
            warnings[0].contains("errorResponses.schema") && warnings[0].contains("\"HttpError\""),
            "{warnings:?}"
        );
        assert_eq!(
            error_ref(&doc),
            &json!({"$ref": "#/components/schemas/Error"})
        );
        assert_eq!(
            doc["components"]["schemas"]["Error"],
            errors::error_schema()
        );
    }
}

#[test]
fn an_inline_error_schema_replaces_the_built_in_body() {
    let schema = json!({
        "type": "object",
        "properties": { "statusCode": { "type": "number" }, "message": { "type": "string" } }
    });
    let doc = error_body_document("error-body-inline", &[], schema.clone());
    assert!(crate::diag::take_warnings().is_empty());
    assert_eq!(
        error_ref(&doc),
        &json!({"$ref": "#/components/schemas/Error"})
    );
    assert_eq!(doc["components"]["schemas"]["Error"], schema);
}
