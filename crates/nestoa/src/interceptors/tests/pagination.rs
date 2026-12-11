//! Tests of a paginating interceptor rewriting a handler's response.

use super::*;

const PAGINATION_DTS: &str = r#"
    export interface DataToPaginate<T> {
        resources: T[];
        totalResources: number;
    }
    interface PaginatedData<T> {
        resources: T[];
        pagination: {
            next: string | null;
            totalResources: number | null;
        };
    }
    export declare class PaginationBodyInterceptor<T>
        implements NestInterceptor<DataToPaginate<T>, PaginatedData<T>> {
        intercept(): unknown;
    }
"#;

#[test]
fn non_exported_local_interface_resolves_in_its_own_file() {
    let (project, _dir, paths) = build("nonexp", &[("pagination.d.ts", PAGINATION_DTS)]);
    let resolved = project.resolve(&paths[0], "PaginatedData");
    assert!(matches!(resolved, Some((_, Symbol::Interface(_)))));
}

#[test]
fn pagination_interceptor_rewrites_response() {
    let (project, _dir, paths) = build(
        "pag",
        &[
            ("pagination.d.ts", PAGINATION_DTS),
            ("project.dto.ts", PROJECT_DTO),
            (
                "projects.controller.ts",
                &paginated_controller("Promise<DataToPaginate<Project>>"),
            ),
        ],
    );
    let config = Config::default();
    let (routes, components) = extract(&config, &project, &[paths[2].clone()]);

    let route = routes.iter().find(|r| r.path == "/projects").unwrap();
    let resp = route.response.as_ref().expect("response schema");

    // Shape is the interceptor's PaginatedData, not the handler's DataToPaginate.
    let props = resp.get("properties").expect("object with properties");
    assert!(
        props.get("pagination").is_some(),
        "pagination block present"
    );
    let items = props
        .get("resources")
        .and_then(|r| r.get("items"))
        .and_then(|i| i.get("$ref"))
        .and_then(|v| v.as_str())
        .expect("resources items $ref");
    assert_eq!(items, "#/components/schemas/Project");

    // The element DTO is registered; the generic wrappers are inlined, not refs.
    let names: Vec<&str> = components.schemas.keys().map(String::as_str).collect();
    assert_eq!(names, ["Project"], "got {names:?}");
}

#[test]
fn pagination_interceptor_rewrites_nullable_response() {
    // A handler that may 404 writes `Promise<DataToPaginate<T> | undefined>`.
    // The `| undefined` must be peeled so the interceptor still binds `T` and
    // emits the transformed PaginatedData shape, not the raw generic wrapper
    // with an unbound `T` (which surfaced as `x-unresolved: T`).
    let (project, _dir, paths) = build(
        "pag_null",
        &[
            ("pagination.d.ts", PAGINATION_DTS),
            ("project.dto.ts", PROJECT_DTO),
            (
                "projects.controller.ts",
                &paginated_controller("Promise<DataToPaginate<Project> | undefined>"),
            ),
        ],
    );
    let config = Config::default();
    let (routes, components) = extract(&config, &project, &[paths[2].clone()]);

    let route = routes.iter().find(|r| r.path == "/projects").unwrap();
    let resp = route.response.as_ref().expect("response schema");
    let props = resp.get("properties").expect("object with properties");
    assert!(
        props.get("pagination").is_some(),
        "pagination block present"
    );
    let items = props
        .get("resources")
        .and_then(|r| r.get("items"))
        .and_then(|i| i.get("$ref"))
        .and_then(|v| v.as_str())
        .expect("resources items $ref");
    assert_eq!(items, "#/components/schemas/Project");
    assert!(!components.schemas.contains_key("DataToPaginate"));
}

#[test]
fn ignore_config_keeps_declared_response() {
    let (project, _dir, paths) = build(
        "ignore",
        &[
            ("pagination.d.ts", PAGINATION_DTS),
            ("project.dto.ts", PROJECT_DTO),
            (
                "projects.controller.ts",
                &paginated_controller("Promise<DataToPaginate<Project>>"),
            ),
        ],
    );
    let mut config = Config::default();
    config.interceptors.insert(
        "PaginationBodyInterceptor".to_string(),
        crate::config::InterceptorConfig {
            ignore: true,
            request_body: None,
            response: None,
        },
    );
    let (routes, _components) = extract(&config, &project, &[paths[2].clone()]);
    let route = routes.iter().find(|r| r.path == "/projects").unwrap();
    let resp = route.response.as_ref().expect("response schema");
    // Untransformed: the declared DataToPaginate<Project> is emitted as a $ref.
    let refstr = resp.get("$ref").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(refstr, "#/components/schemas/DataToPaginateProject");
}

#[test]
fn non_matching_return_type_is_left_untransformed() {
    let (project, _dir, paths) = build(
        "nomatch",
        &[
            ("pagination.d.ts", PAGINATION_DTS),
            ("project.dto.ts", PROJECT_DTO),
            // Handler returns a bare Project, which does not match `DataToPaginate<T>`.
            (
                "projects.controller.ts",
                &paginated_controller("Promise<Project>"),
            ),
        ],
    );
    let config = Config::default();
    let (routes, _components) = extract(&config, &project, &[paths[2].clone()]);
    let route = routes.iter().find(|r| r.path == "/projects").unwrap();
    let resp = route.response.as_ref().expect("response schema");
    let refstr = resp.get("$ref").and_then(|v| v.as_str()).unwrap_or("");
    assert_eq!(refstr, "#/components/schemas/Project");
}
