//! Tests of `to_openapi`: versions, sorting, pruning, operation ids and security.

use super::*;

/// Like `route`, but its response body `$ref`s the named component schema,
/// so the schema survives tree-shaking.
fn route_ref(method: HttpMethod, path: &str, schema_ref: &str) -> Route {
    use serde_json::json;
    let mut r = route(method, path);
    r.response = Some(json!({"$ref": format!("#/components/schemas/{schema_ref}")}));
    r
}

#[test]
fn to_openapi_emits_3_1_by_default_and_downgrades_on_request() {
    use crate::config::OpenApiVersion;
    use crate::schema::ComponentSchemas;
    use serde_json::json;

    let build = |version: OpenApiVersion| {
        let mut components = ComponentSchemas::default();
        components.insert(
            "Account",
            json!({
                "type": "object",
                "properties": {
                    "label": {"type": ["string", "null"]},
                    "owner": {"anyOf": [{"$ref": "#/components/schemas/Owner"}, {"type": "null"}]},
                    "range": {"type": "array", "prefixItems": [{"type": "number"}, {"type": "number"}], "items": false}
                }
            }),
        );
        components.insert("Owner", json!({"type": "object"}));
        let config = Config {
            openapi_version: version,
            ..Config::default()
        };
        to_openapi(
            &config,
            &[route_ref(HttpMethod::Get, "/accounts", "Account")],
            components,
        )
    };

    let v31 = build(OpenApiVersion::V31);
    assert_eq!(v31["openapi"], "3.1.0");
    let props = &v31["components"]["schemas"]["Account"]["properties"];
    assert_eq!(props["label"]["type"], json!(["string", "null"]));
    assert!(props["owner"]["anyOf"].is_array());
    assert!(props["range"]["prefixItems"].is_array());

    let v30 = build(OpenApiVersion::V30);
    assert_eq!(v30["openapi"], "3.0.3");
    let props = &v30["components"]["schemas"]["Account"]["properties"];
    assert_eq!(props["label"], json!({"type": "string", "nullable": true}));
    // The nullable wrapper is gone; the reference survives and still keeps
    // `Owner` reachable for tree-shaking.
    assert_eq!(
        props["owner"],
        json!({"$ref": "#/components/schemas/Owner"})
    );
    assert!(v30["components"]["schemas"].get("Owner").is_some());
    assert_eq!(
        props["range"],
        json!({"type": "array", "items": {"type": "number"}, "maxItems": 2})
    );
}

#[test]
fn to_openapi_sorts_paths_methods_and_schemas() {
    use crate::schema::ComponentSchemas;
    use serde_json::json;

    // Feed routes, methods, and schemas in deliberately non-alphabetical order.
    // Each route references a schema so all three survive tree-shaking.
    let routes = vec![
        route_ref(HttpMethod::Post, "/users", "Zebra"),
        route_ref(HttpMethod::Get, "/users", "Apple"),
        route_ref(HttpMethod::Get, "/accounts", "Mango"),
    ];
    let mut components = ComponentSchemas::default();
    components.insert("Zebra", json!({"type": "object"}));
    components.insert("Apple", json!({"type": "object"}));
    components.insert("Mango", json!({"type": "object"}));

    let doc = to_openapi(&Config::default(), &routes, components);

    // Paths are alphabetical.
    let path_keys: Vec<&String> = doc["paths"].as_object().unwrap().keys().collect();
    assert_eq!(path_keys, vec!["/accounts", "/users"]);

    // Methods within a path are alphabetical (get before post).
    let method_keys: Vec<&String> = doc["paths"]["/users"].as_object().unwrap().keys().collect();
    assert_eq!(method_keys, vec!["get", "post"]);

    // Component schemas are alphabetical.
    let schema_keys: Vec<&String> = doc["components"]["schemas"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(schema_keys, vec!["Apple", "Mango", "Zebra"]);
}

#[test]
fn to_openapi_is_idempotent_under_input_reordering() {
    use crate::schema::ComponentSchemas;
    use serde_json::json;

    // Build a document from routes and schemas supplied in arbitrary order.
    let build = |routes: &[Route], schema_order: &[&str]| {
        let mut components = ComponentSchemas::default();
        for name in schema_order {
            components.insert(name, json!({"type": "object"}));
        }
        to_openapi(&Config::default(), routes, components)
    };

    let forward = vec![
        route_ref(HttpMethod::Get, "/a", "Beta"),
        route_ref(HttpMethod::Post, "/a", "Alpha"),
        route_ref(HttpMethod::Get, "/b", "Gamma"),
        route(HttpMethod::Delete, "/b"),
    ];
    let mut shuffled = forward.clone();
    shuffled.reverse();

    // Same API surface, different route AND schema declaration order ->
    // byte-identical output. This is the refactor-stability guarantee.
    let a = serde_json::to_string(&build(&forward, &["Beta", "Alpha", "Gamma"])).unwrap();
    let b = serde_json::to_string(&build(&shuffled, &["Gamma", "Beta", "Alpha"])).unwrap();
    assert_eq!(a, b);
}

#[test]
fn to_openapi_prunes_unused_schemas() {
    use crate::schema::ComponentSchemas;
    use serde_json::json;

    // `Used` is referenced by a route response; `Nested` is referenced only
    // by `Used` (so it must survive transitively); `Orphan` is referenced by
    // nobody and must be dropped.
    let routes = vec![route_ref(HttpMethod::Get, "/things", "Used")];
    let mut components = ComponentSchemas::default();
    components.insert(
        "Used",
        json!({
            "type": "object",
            "properties": { "child": { "$ref": "#/components/schemas/Nested" } }
        }),
    );
    components.insert("Nested", json!({"type": "object"}));
    components.insert("Orphan", json!({"type": "object"}));

    let doc = to_openapi(&Config::default(), &routes, components);

    let schema_keys: Vec<&String> = doc["components"]["schemas"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    assert_eq!(schema_keys, vec!["Nested", "Used"]);
}

#[test]
fn to_openapi_omits_components_when_all_schemas_unused() {
    use crate::schema::ComponentSchemas;
    use serde_json::json;

    // A schema referenced by no route leaves the document with no
    // `components` section at all, rather than an empty one.
    let routes = vec![route(HttpMethod::Get, "/things")];
    let mut components = ComponentSchemas::default();
    components.insert("Orphan", json!({"type": "object"}));

    let doc = to_openapi(&Config::default(), &routes, components);
    assert!(doc.as_object().unwrap().get("components").is_none());
}

#[test]
fn operation_ids_name_the_handler_and_are_unique() {
    let (routes, components) = extract_with(
        "operation-ids",
        &[
            (
                "books.ts",
                r#"
                @Controller('books')
                export class BooksController {
                    @Get() list(): string { return ''; }
                    @Get([':id', 'by-slug/:id']) get(@Param('id') id: string): string { return ''; }
                }
                "#,
            ),
            (
                "authors.ts",
                "@Controller('authors') export class AuthorsController { @Get() list(): string { return ''; } }",
            ),
        ],
        &["books.ts", "authors.ts"],
        Config::default(),
    );
    let doc = to_openapi(&Config::default(), &routes, components);
    let id = |path: &str| doc["paths"][path]["get"]["operationId"].clone();
    assert_eq!(id("/books"), "BooksController_list");
    assert_eq!(id("/books/by-slug/{id}"), "BooksController_get");
    assert_eq!(id("/books/{id}"), "BooksController_get_2");
    assert_eq!(id("/authors"), "AuthorsController_list");
}

const SECURED_CONTROLLER: &str = r#"
    @Controller('pets')
    export class PetsController {
        @Get() list(): string { return ''; }
        @Get('open') @Unprotected() open(): string { return ''; }
        @Post('hook') @Unprotected() hook(@Headers('Authorization') auth: string): void {}
        @Post('maybe') @Unprotected() maybe(@Headers('authorization') auth?: string): void {}
    }
"#;

#[test]
fn guarded_operations_declare_a_security_requirement() {
    let doc = document("security", SECURED_CONTROLLER);
    assert_eq!(
        doc["components"]["securitySchemes"],
        json!({"bearerAuth": {"type": "http", "scheme": "bearer"}})
    );
    let security = |path: &str, method: &str| doc["paths"][path][method].get("security").cloned();
    assert_eq!(security("/pets", "get"), Some(json!([{"bearerAuth": []}])));
    assert_eq!(security("/pets/open", "get"), Some(json!([])));
    assert_eq!(
        security("/pets/hook", "post"),
        Some(json!([{"bearerAuth": []}]))
    );
    assert_eq!(
        security("/pets/maybe", "post"),
        Some(json!([{}, {"bearerAuth": []}]))
    );
    assert!(doc.get("security").is_none());
}

#[test]
fn the_security_scheme_is_configurable() {
    let config: Config = serde_json::from_value(json!({
        "security": {"name": "apiKey", "scheme": {"type": "apiKey", "in": "header", "name": "X-Api-Key"}},
        "errorResponses": {"auth": "none"},
    }))
    .unwrap();
    let doc = document_with("security-custom", SECURED_CONTROLLER, config);
    assert_eq!(
        doc["components"]["securitySchemes"],
        json!({"apiKey": {"type": "apiKey", "in": "header", "name": "X-Api-Key"}})
    );
    assert_eq!(doc["paths"]["/pets"]["get"]["security"], json!([]));
    assert_eq!(
        doc["paths"]["/pets/hook"]["post"]["security"],
        json!([{"apiKey": []}])
    );

    let off: Config = serde_json::from_value(json!({"security": {"enabled": false}})).unwrap();
    let doc = document_with("security-off", SECURED_CONTROLLER, off);
    assert!(doc["components"].get("securitySchemes").is_none(), "{doc}");
    assert!(doc["paths"]["/pets"]["get"].get("security").is_none());
}

#[test]
fn the_3_0_downgrade_keeps_security_requirements() {
    let config: Config = serde_json::from_value(json!({
        "openapiVersion": "3.0.3",
        "security": {"name": "const"},
    }))
    .unwrap();
    let doc = document_with("security-30", SECURED_CONTROLLER, config);
    assert_eq!(
        doc["paths"]["/pets"]["get"]["security"],
        json!([{"const": []}])
    );
    assert_eq!(
        doc["components"]["securitySchemes"]["const"],
        json!({"type": "http", "scheme": "bearer"})
    );
}

#[test]
fn the_3_0_downgrade_keeps_oauth_scope_names() {
    let config: Config = serde_json::from_value(json!({
        "openapiVersion": "3.0.3",
        "security": {"name": "oauth", "scheme": {"type": "oauth2", "flows": {"clientCredentials": {
            "tokenUrl": "https://auth.example.com/token",
            "scopes": {"const": "Read books"},
        }}}},
    }))
    .unwrap();
    let doc = document_with("security-oauth-30", SECURED_CONTROLLER, config);
    assert_eq!(
        doc["components"]["securitySchemes"]["oauth"]["flows"]["clientCredentials"]["scopes"],
        json!({"const": "Read books"})
    );
}
