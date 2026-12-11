//! Tests of controller hierarchies, handlers, verb decorators and statuses.

use super::*;

#[test]
fn http_code_resolves_imported_numeric_const() {
    // `@HttpCode(MULTI_STATUS)` where the constant is declared in one module
    // and re-exported through a barrel (`export *`) — as when a service
    // imports `MULTI_STATUS` from a shared constants package.
    let controller = r#"
        import { MULTI_STATUS } from './lib';

        @Controller('batch')
        export class BatchController {
            @Post()
            @HttpCode(MULTI_STATUS)
            public async create(): Promise<string> { return ''; }
        }
    "#;
    let (routes, _components) = extract_from(
        "httpcode-const",
        &[
            ("batch.controller.ts", controller),
            ("lib.ts", "export * from './constants';"),
            ("constants.ts", "export const MULTI_STATUS = 207;"),
        ],
        "batch.controller.ts",
    );
    let post = routes
        .iter()
        .find(|r| r.method == HttpMethod::Post)
        .unwrap();
    assert_eq!(post.status_code, 207);
}

#[test]
fn handlers_are_found_in_deep_hierarchies_and_cycles_end() {
    let mut base = String::from("export class L0 { @Get('deepest') deepest() {} }\n");
    for i in 1..=20 {
        base.push_str(&format!("export class L{i} extends L{} {{}}\n", i - 1));
    }
    base.push_str("export class A extends B {}\nexport class B extends A {}\n");
    let (routes, _) = extract_from(
        "deep",
        &[
            ("base.ts", &base),
            (
                "ctrl.ts",
                "import { L20, A } from './base';\nimport * as Base from './base';\n\
                 @Controller('deep') export class DeepController extends L20 {}\n\
                 @Controller('cycle') export class CycleController extends A { @Get() own() {} }\n\
                 @Controller('qualified') export class QualifiedController extends Base.L0 {}\n\
                 export class Computed { @Get('list') ['list']() {} }\n\
                 @Controller('computed') export class ComputedController extends Computed { ['local']() {} }\n\
                 export class Shadowed { @Get('old') ['same']() {} @Get('old1') [1]() {} }\n\
                 @Controller('shadow') export class ShadowController extends Shadowed { @Get('new') ['same']() {} 1() {} }",
            ),
        ],
        "ctrl.ts",
    );
    find(&routes, HttpMethod::Get, "/deep/deepest");
    find(&routes, HttpMethod::Get, "/cycle");
    find(&routes, HttpMethod::Get, "/qualified/deepest");
    find(&routes, HttpMethod::Get, "/computed/list");
    find(&routes, HttpMethod::Get, "/shadow/new");
    assert!(
        !routes
            .iter()
            .any(|r| r.path == "/shadow/old" || r.path == "/shadow/old1")
    );
}

#[test]
fn an_overloaded_handler_is_extracted() {
    let routes = extract_routes(
        "overload",
        r#"
        @Controller('items')
        export class ItemsController {
            get(id: string): string;
            get(id: number): string;
            @Get(':id')
            get(id: string | number): string { return ''; }
        }
        "#,
    );
    assert_eq!(routes.len(), 1);
    find(&routes, HttpMethod::Get, "/items/{id}");
}

#[test]
fn inherited_handlers_are_extracted() {
    let (routes, _) = extract_from(
        "inherited",
        &[
            (
                "base.ts",
                "export class Item { id: string; }\n\
                 export class Root { @Get('root') root(): Item { return null as any; } }\n\
                 export class BaseCrud extends Root {\n\
                   @Get('inherited') inherited(): Item { return null as any; }\n\
                   @Get('shadowed') shadowed() {}\n\
                 }",
            ),
            (
                "ctrl.ts",
                r#"
                import { BaseCrud } from './base';
                @Controller('crud')
                export class CrudController extends BaseCrud {
                    @Get('own') own() {}
                    @Post('shadowed') shadowed() {}
                }
                "#,
            ),
        ],
        "ctrl.ts",
    );
    let mut found: Vec<String> = routes
        .iter()
        .map(|r| format!("{} {} {}", r.method.as_lower(), r.path, r.handler))
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            "get /crud/inherited CrudController.inherited",
            "get /crud/own CrudController.own",
            "get /crud/root CrudController.root",
            "post /crud/shadowed CrudController.shadowed",
        ]
    );
    let inherited = find(&routes, HttpMethod::Get, "/crud/inherited");
    assert_eq!(
        inherited.response,
        Some(json!({"$ref": "#/components/schemas/Item"}))
    );
}

#[test]
fn default_exported_controllers_are_extracted() {
    let routes = extract_routes(
        "default-export",
        r#"
        @Controller('items')
        export default class ItemsController {
            @Get()
            list() {}
        }
        "#,
    );
    assert_eq!(find(&routes, HttpMethod::Get, "/items").tags, ["Items"]);
    let (anonymous, _) = extract_from(
        "anonymous",
        &[(
            "bank-accounts.controller.ts",
            "@Controller('accounts') export default class { @Get() list() {} }",
        )],
        "bank-accounts.controller.ts",
    );
    let route = find(&anonymous, HttpMethod::Get, "/accounts");
    assert_eq!(route.tags, ["BankAccounts"]);
    assert_eq!(route.handler, "BankAccountsController.list");
}

#[test]
fn the_topmost_verb_decorator_wins() {
    let routes = extract_routes(
        "stacked",
        r#"
        @Controller('items')
        export class ItemsController {
            @Get('a')
            @Post('b')
            stacked() {}
        }
        "#,
    );
    assert_eq!(routes.len(), 1);
    find(&routes, HttpMethod::Get, "/items/a");
}

#[test]
fn default_status_is_201_for_post_and_200_otherwise() {
    let routes = extract_routes(
        "default-status",
        r#"
        @Controller('items')
        export class ItemsController {
            @Post()
            create() {}
            @Delete(':id')
            remove() {}
            @Put(':id')
            replace() {}
        }
        "#,
    );
    assert_eq!(find(&routes, HttpMethod::Post, "/items").status_code, 201);
    assert_eq!(
        find(&routes, HttpMethod::Delete, "/items/{id}").status_code,
        200
    );
    assert_eq!(
        find(&routes, HttpMethod::Put, "/items/{id}").status_code,
        200
    );
}

#[test]
fn http_code_resolves_enum_members() {
    let controller = r#"
        import { HttpStatus, HttpStatus as Status } from '@nestjs/common';
        import { Codes } from './codes';
        const settings = { code: 299 };

        @Controller('items')
        export class ItemsController {
            @Delete(':id')
            @HttpCode(HttpStatus.NO_CONTENT)
            remove() {}
            @Post()
            @HttpCode(Status.OK)
            create() {}
            @Put(':id')
            @HttpCode(Codes.Later)
            replace() {}
            @Patch(':id')
            @HttpCode(settings.code)
            update() {}
            @Get(':id')
            @HttpCode(Codes.Next)
            read() {}
        }
    "#;
    let (routes, _) = extract_from(
        "httpcode-enum",
        &[
            ("ctrl.ts", controller),
            (
                "codes.ts",
                "export enum Codes { Label = 'x', Accepted = 202, Later, Sum = 'ab'.length, Next }",
            ),
        ],
        "ctrl.ts",
    );
    let status = |m, p| find(&routes, m, p).status_code;
    assert_eq!(status(HttpMethod::Delete, "/items/{id}"), 204);
    assert_eq!(status(HttpMethod::Post, "/items"), 200);
    assert_eq!(status(HttpMethod::Put, "/items/{id}"), 203);
    assert_eq!(status(HttpMethod::Patch, "/items/{id}"), 299);
    // A member whose implicit value follows an unsupported initialiser
    // falls back to the method default.
    assert_eq!(status(HttpMethod::Get, "/items/{id}"), 200);
}

#[test]
fn all_expands_to_every_method_with_status_200() {
    let routes = extract_routes(
        "all",
        r#"
        @Controller('proxy')
        export class ProxyController {
            @All()
            forward() {}
        }
        "#,
    );
    assert_eq!(routes.len(), ALL_METHODS.len());
    for method in ALL_METHODS {
        assert_eq!(find(&routes, method, "/proxy").status_code, 200);
    }
    let doc = to_openapi(&Config::default(), &routes, ComponentSchemas::default());
    let ops: Vec<&String> = doc["paths"]["/proxy"].as_object().unwrap().keys().collect();
    assert_eq!(
        ops,
        [
            "delete", "get", "head", "options", "patch", "post", "put", "trace"
        ]
    );
}

#[test]
fn first_of_all_and_explicit_verb_serves_the_method() {
    let summaries = |name, body| {
        let routes = extract_routes(name, body);
        let doc = to_openapi(&Config::default(), &routes, ComponentSchemas::default());
        let ops = &doc["paths"]["/proxy"];
        (
            ops["get"]["summary"].clone(),
            ops["post"]["summary"].clone(),
        )
    };
    let explicit_first = summaries(
        "explicit-first",
        r#"
        @Controller('proxy')
        export class ProxyController {
            /** Explicit read */
            @Get()
            read() {}
            /** Catch-all */
            @All()
            forward() {}
        }
        "#,
    );
    assert_eq!(explicit_first, (json!("Explicit read"), json!("Catch-all")));
    let all_first = summaries(
        "all-first",
        r#"
        @Controller('proxy')
        export class ProxyController {
            /** Catch-all */
            @All()
            forward() {}
            /** Explicit read */
            @Get()
            read() {}
        }
        "#,
    );
    assert_eq!(all_first, (json!("Catch-all"), json!("Catch-all")));
    assert_eq!(crate::diag::take_warnings(), Vec::<String>::new());
}

#[test]
fn two_explicit_handlers_on_one_route_warn() {
    crate::diag::take_warnings();
    let routes = extract_routes(
        "duplicate",
        r#"
        @Controller('items')
        export class ItemsController {
            /** First */
            @Get()
            list() {}
            /** Second */
            @Get()
            listAgain() {}
        }
        "#,
    );
    let doc = to_openapi(&Config::default(), &routes, ComponentSchemas::default());
    assert_eq!(doc["paths"]["/items"]["get"]["summary"], json!("Second"));
    assert_eq!(
        crate::diag::take_warnings(),
        ["GET /items: ItemsController.listAgain overrides ItemsController.list"]
    );
}

#[test]
fn same_named_handlers_from_two_files_warn() {
    crate::diag::take_warnings();
    let first = route(HttpMethod::Get, "/ping");
    let second = Route {
        file: PathBuf::from("other.ts"),
        ..first.clone()
    };
    to_openapi(
        &Config::default(),
        &[first, second],
        ComponentSchemas::default(),
    );
    assert_eq!(
        crate::diag::take_warnings(),
        ["GET /ping: Test.get (other.ts) overrides Test.get (test.ts)"]
    );
}
