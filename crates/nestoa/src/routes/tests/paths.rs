//! Tests of path joining, path parameters, versioning and the global prefix.

use super::*;

fn concrete(prefix: Option<&str>, base: &str, sub: Option<&str>) -> Vec<String> {
    concrete_paths(&join_paths(prefix, base, sub))
        .into_iter()
        .map(|p| p.path)
        .collect()
}

#[test]
fn joins_paths_and_converts_params() {
    assert_eq!(concrete(None, "users", Some(":id")), ["/users/{id}"]);
    assert_eq!(
        concrete(Some("/api"), "v1/users", Some("")),
        ["/api/v1/users"]
    );
    assert_eq!(concrete(None, "", None), ["/"]);
    assert_eq!(
        concrete(None, "files", Some(":fileId/raw")),
        ["/files/{fileId}/raw"]
    );
}

#[test]
fn optional_and_constrained_params_give_valid_paths() {
    assert_eq!(
        concrete(None, "items", Some(":id?")),
        ["/items/{id}", "/items"]
    );
    assert_eq!(
        concrete(None, "files", Some(":file.:ext?")),
        ["/files/{file}.{ext}", "/files/{file}"]
    );
    assert_eq!(
        concrete(None, "users", Some("{/:id}/posts")),
        ["/users/{id}/posts", "/users/posts"]
    );
    let escaped = concrete_paths(&join_paths(None, "re", Some(":v(a\\)b)/x")));
    assert_eq!(escaped.len(), 1);
    assert_eq!(escaped[0].path, "/re/{v}/x");
    assert_eq!(
        escaped[0].patterns,
        [("v".to_string(), "^(?:a\\)b)$".to_string())]
    );
    let braced = concrete_paths(&join_paths(None, "re", Some(":id(\\d{2})")));
    assert_eq!(braced.len(), 1);
    assert_eq!(
        braced[0].patterns,
        [("id".to_string(), "^(?:\\d{2})$".to_string())]
    );
    let constrained = concrete_paths(&join_paths(None, "re", Some(":id(\\d+)/x")));
    assert_eq!(constrained.len(), 1);
    assert_eq!(constrained[0].path, "/re/{id}/x");
    assert_eq!(
        constrained[0].patterns,
        [("id".to_string(), "^(?:\\d+)$".to_string())]
    );
}

#[test]
fn matches_route_suffix() {
    assert!(path_matches_suffix("/pets/{id}/cats", "cats"));
    assert!(path_matches_suffix("/pets/{id}/cats", "/cats/"));
    assert!(path_matches_suffix("/pets/{id}/cats/latest", "cats/latest"));
    assert!(path_matches_suffix("/cats", "cats"));
    // A bare substring that isn't a trailing segment must not match.
    assert!(!path_matches_suffix("/pets/{id}/cats", "ats"));
    assert!(!path_matches_suffix("/pets/{id}/dogs", "cats"));
    assert!(!path_matches_suffix("/pets/{id}/cats", ""));
}

#[test]
fn strips_controller_suffix() {
    assert_eq!(
        strip_suffix_ci("AccountController", "Controller"),
        "Account"
    );
    assert_eq!(strip_suffix_ci("Account", "Controller"), "Account");
}

/// Build a `Project` from one in-memory controller file and extract routes.
fn extract_paths(name: &str, body: &str) -> Vec<(HttpMethod, String)> {
    use crate::config::Config;
    use crate::parse::ParsingContext;
    use crate::schema::ComponentSchemas;

    let dir = std::env::temp_dir().join(format!("nestoa-routes-{}-{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let path = dir.join("ctrl.ts");
    std::fs::write(&path, body).unwrap();

    let parser = ParsingContext::default();
    let mut project = Project::default();
    project.add(parser.parse_file(&path).unwrap());

    let config = Config::default();
    let entry = vec![path];
    let mut components = ComponentSchemas::default();
    let routes = {
        let mut ex = Extractor {
            config: &config,
            bootstrap: &crate::globalprefix::Bootstrap::default(),
            project: &project,
            entry_files: &entry,
            components: &mut components,
        };
        ex.extract_all()
    };
    routes.into_iter().map(|r| (r.method, r.path)).collect()
}

#[test]
fn expands_multi_path_controller_and_route_cross_product() {
    let routes = extract_paths(
        "multi",
        r#"
        @Controller([
            'organizations/:organizationId/libraries',
            'organizations/:organizationId/projects/:projectId/libraries',
        ])
        export class ServiceAccountsController {
            @Get([':bookId/chapters', ':bookId/reviews'])
            findAll() {}
        }
        "#,
    );
    let paths: Vec<String> = routes.iter().map(|(_, p)| p.clone()).collect();
    assert_eq!(paths.len(), 4, "2 base paths x 2 sub paths");
    assert!(
        paths.contains(&"/organizations/{organizationId}/libraries/{bookId}/chapters".to_string())
    );
    assert!(
        paths.contains(&"/organizations/{organizationId}/libraries/{bookId}/reviews".to_string())
    );
    assert!(
        paths.contains(
            &"/organizations/{organizationId}/projects/{projectId}/libraries/{bookId}/chapters"
                .to_string()
        )
    );
    assert!(
        paths.contains(
            &"/organizations/{organizationId}/projects/{projectId}/libraries/{bookId}/reviews"
                .to_string()
        )
    );
}

fn path_param_names(route: &Route) -> Vec<&str> {
    route
        .parameters
        .iter()
        .filter(|p| p.location == ParamLocation::Path)
        .map(|p| p.name.as_str())
        .collect()
}

#[test]
fn uri_versioning_adds_a_version_segment() {
    crate::diag::take_warnings();
    let (routes, _) = extract_with(
        "versioning",
        &[
            (
                "main.ts",
                "app.setGlobalPrefix('api');\n\
                 app.enableVersioning({ type: VersioningType.URI, defaultVersion: '1' });",
            ),
            (
                "ctrl.ts",
                r#"
                @Controller({ path: 'items', version: ['2', '3'] })
                export class ItemsController {
                    @Get() list() {}
                    @Get() @Version('4') listV4() {}
                    @Get('ping') @Version(VERSION_NEUTRAL) ping() {}
                }
                @Controller('plain')
                export class PlainController {
                    @Get() get() {}
                }
                "#,
            ),
        ],
        &["main.ts", "ctrl.ts"],
        crate::config::Config::default(),
    );
    let mut found: Vec<&str> = routes.iter().map(|r| r.path.as_str()).collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            "/api/items/ping",
            "/api/v1/plain",
            "/api/v2/items",
            "/api/v3/items",
            "/api/v4/items"
        ]
    );
    assert_eq!(crate::diag::take_warnings(), Vec::<String>::new());
}

#[test]
fn an_unreadable_version_leaves_the_route_out_and_a_ref_pattern_is_wrapped() {
    crate::diag::take_warnings();
    let (routes, _) = extract_with(
        "version-unreadable",
        &[
            ("main.ts", "app.enableVersioning({ defaultVersion: '1' });"),
            (
                "ctrl.ts",
                r#"
                export type Code = string;
                @Controller('items')
                export class ItemsController {
                    @Get() @Version(getVersion()) dynamic() {}
                    static helper() {}
                    @Get('static') static decorated() {}
                    @Get(':code(\\d+)') byCode(@Param('code') code: Code) {}
                }
                const path = 'short';
                const version = '7';
                @Controller({ path, version })
                export class ShortController {
                    @Get() list() {}
                }
                const OPTIONS = { path: 'held', version: '9' };
                @Controller(OPTIONS)
                export class HeldController {
                    @Get() list() {}
                }
                @Controller({ path: 'wrapped', version: '8' } as const)
                export class WrappedController {
                    @Get() list() {}
                }
                @Controller({ path: 'other', version: getVersion() })
                export class OtherController {
                    @Get() list() {}
                }
                "#,
            ),
        ],
        &["main.ts", "ctrl.ts"],
        crate::config::Config::default(),
    );
    assert_eq!(routes.len(), 4);
    find(&routes, HttpMethod::Get, "/v9/held");
    find(&routes, HttpMethod::Get, "/v7/short");
    find(&routes, HttpMethod::Get, "/v8/wrapped");
    let route = find(&routes, HttpMethod::Get, "/v1/items/{code}");
    assert_eq!(
        route.parameters[0].schema,
        json!({"allOf": [{"$ref": "#/components/schemas/Code"}], "pattern": "^(?:\\d+)$"})
    );
    assert_eq!(
        crate::diag::take_warnings(),
        [
            "ItemsController.dynamic: cannot evaluate its @Version; its routes are left out",
            "OtherController: cannot evaluate its controller version; its routes are left out"
        ]
    );
}

#[test]
fn global_prefix_exclude_leaves_routes_unprefixed() {
    let (routes, _) = extract_with(
        "prefix-exclude",
        &[
            (
                "main.ts",
                "app.setGlobalPrefix('api', { exclude: ['health', \
                 { path: 'items/:id', method: RequestMethod.GET }, 'public/(.*)'] });",
            ),
            (
                "ctrl.ts",
                r#"
                @Controller()
                export class AppController {
                    @Get('health') health() {}
                    @Get('items/:itemId(\\d+)') get() {}
                    @Delete('items/:itemId(\\d+)') remove() {}
                    @Get('public/docs/x') docs() {}
                    @Get('other') other() {}
                }
                "#,
            ),
        ],
        &["main.ts", "ctrl.ts"],
        crate::config::Config::default(),
    );
    let mut found: Vec<String> = routes
        .iter()
        .map(|r| format!("{} {}", r.method.as_lower(), r.path))
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            "delete /api/items/{itemId}",
            "get /api/other",
            "get /health",
            "get /items/{itemId}",
            "get /public/docs/x",
        ]
    );
}

#[test]
fn a_constrained_param_carries_its_pattern() {
    let routes = extract_routes(
        "pattern",
        r#"
        @Controller('re')
        export class ReController {
            @Get(':id(\\d+)')
            get(@Param('id') id: string) {}
            @Get(':slug?')
            maybe(@Param('slug') slug: string) {}
        }
        "#,
    );
    let get = find(&routes, HttpMethod::Get, "/re/{id}");
    assert_eq!(
        get.parameters[0].schema,
        json!({"type": "string", "pattern": "^(?:\\d+)$"})
    );
    assert!(path_param_names(find(&routes, HttpMethod::Get, "/re")).is_empty());
    find(&routes, HttpMethod::Get, "/re/{slug}");
}

#[test]
fn non_literal_paths_are_evaluated() {
    crate::diag::take_warnings();
    let (routes, _) = extract_from(
        "non-literal",
        &[
            (
                "routes.ts",
                "export const BASE = 'things';\n\
                 const SHORT = 'short';\n\
                 const NESTED = { DEEP: 'deep' };\n\
                 export const ROUTES = { LIST: 'list', ITEM: { ONE: ':id' }, SHORT, NESTED } as const;\n\
                 export enum Alias { CAT = 'cat' }\n\
                 export const BOTH = ['a', 'b'];\n\
                 export const ALIAS = BOTH;\n\
                 export const GROUPS = { PAIR: ['c', 'd'] };",
            ),
            (
                "ctrl.ts",
                r#"
                import { BASE, ROUTES, Alias, BOTH, ALIAS, GROUPS } from './routes';
                import * as Routes from './routes';
                const LOCAL = 'local';
                let MUTABLE = 'old';
                MUTABLE = 'new';
                @Controller(BASE)
                export class ThingsController {
                    @Get(ROUTES.LIST) list() {}
                    @Get(ROUTES.ITEM.ONE) one() {}
                    @Get(ROUTES.SHORT) short() {}
                    @Get(ROUTES.NESTED.DEEP) deep() {}
                    @Get(`redirect/${Alias.CAT}`) cat() {}
                    @Get(LOCAL + '/x') local() {}
                    @Get(`v${1 + 1}`) sum() {}
                    @Get(BOTH) both() {}
                    @Get(ALIAS) alias() {}
                    @Get(Routes.ROUTES.SHORT + '/ns') namespaced() {}
                    @Get(GROUPS.PAIR) pair() {}
                    @Get(UNKNOWN) unknown() {}
                    @Get(MUTABLE) mutable() {}
                }
                "#,
            ),
        ],
        "ctrl.ts",
    );
    let mut paths: Vec<&str> = routes.iter().map(|r| r.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "/things/a",
            "/things/a",
            "/things/b",
            "/things/b",
            "/things/c",
            "/things/d",
            "/things/deep",
            "/things/list",
            "/things/local/x",
            "/things/redirect/cat",
            "/things/short",
            "/things/short/ns",
            "/things/v2",
            "/things/{id}"
        ]
    );
    assert_eq!(
        crate::diag::take_warnings(),
        [
            "ThingsController.unknown: cannot evaluate the path UNKNOWN; its routes are left out",
            "ThingsController.mutable: cannot evaluate the path MUTABLE; its routes are left out"
        ]
    );
}

#[test]
fn paths_differing_only_in_param_names_warn() {
    crate::diag::take_warnings();
    let routes = [
        route(HttpMethod::Get, "/users/{id}"),
        route(HttpMethod::Delete, "/users/{slug}"),
        route(HttpMethod::Get, "/users/{id}/posts"),
    ];
    to_openapi(&Config::default(), &routes, ComponentSchemas::default());
    assert_eq!(
        crate::diag::take_warnings(),
        [
            "paths /users/{id} and /users/{slug} differ only in parameter names, which OpenAPI forbids"
        ]
    );
}

#[test]
fn path_params_follow_each_concrete_path() {
    let routes = extract_routes(
        "sibling-params",
        r#"
        @Controller('orgs/:orgId/items')
        export class ItemsController {
            @Get([':id', 'all'])
            get(@Param('id') id: string, @Query('q') q?: string) {}
        }
        "#,
    );
    let one = find(&routes, HttpMethod::Get, "/orgs/{orgId}/items/{id}");
    assert_eq!(path_param_names(one), ["id", "orgId"]);
    let all = find(&routes, HttpMethod::Get, "/orgs/{orgId}/items/all");
    assert_eq!(path_param_names(all), ["orgId"]);
    // Non-path parameters are untouched.
    assert!(all.parameters.iter().any(|p| p.name == "q"));
    let synthesized = all.parameters.iter().find(|p| p.name == "orgId").unwrap();
    assert!(synthesized.required);
    assert_eq!(synthesized.schema, json!({ "type": "string" }));
}

#[test]
fn single_path_controller_still_yields_one_route() {
    let routes = extract_paths(
        "single",
        r#"
        @Controller('users')
        export class UsersController {
            @Get(':id')
            findOne() {}
        }
        "#,
    );
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].1, "/users/{id}");
}
