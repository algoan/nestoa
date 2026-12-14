//! Tests of config overrides, stacked interceptors and envelope outputs.

use super::*;

fn signed_controller() -> String {
    r#"
        import { Project } from './project.dto';

        @Controller('books')
        export class BooksController {
            @Get([':id', ':id/signed'])
            @UseInterceptors(new SigningInterceptor('role'))
            public async findById(): Promise<Project> {
                return null as any;
            }
        }
    "#
    .to_string()
}

#[test]
fn response_override_applies_only_to_matching_path() {
    let (project, _dir, paths) = build(
        "signed",
        &[
            ("project.dto.ts", PROJECT_DTO),
            ("books.controller.ts", &signed_controller()),
        ],
    );
    let mut config = Config::default();
    config.interceptors.insert(
        "SigningInterceptor".to_string(),
        crate::config::InterceptorConfig {
            ignore: false,
            request_body: None,
            response: Some(crate::config::ResponseOverride {
                when_path_ends_with: Some("/signed".to_string()),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "protected": { "type": "string" },
                        "payload": { "type": "string" },
                        "signature": { "type": "string" }
                    },
                    "required": ["protected", "payload", "signature"]
                }),
            }),
        },
    );
    let (routes, _components) = extract(&config, &project, &[paths[1].clone()]);

    let signed = routes
        .iter()
        .find(|r| r.path.ends_with("/signed"))
        .expect("signed route present");
    let plain = routes
        .iter()
        .find(|r| !r.path.ends_with("/signed"))
        .expect("plain sibling present");

    // The /signed sibling carries the configured JWS envelope.
    let signed_resp = signed.response.as_ref().expect("signed response schema");
    let props = signed_resp
        .get("properties")
        .expect("signed object with properties");
    assert!(props.get("protected").is_some());
    assert!(props.get("payload").is_some());
    assert!(props.get("signature").is_some());

    // The plain sibling keeps the handler's declared Project shape untouched.
    let plain_resp = plain.response.as_ref().expect("plain response schema");
    let refstr = plain_resp
        .get("$ref")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert_eq!(refstr, "#/components/schemas/Project");
}

#[test]
fn response_override_without_suffix_applies_to_all_paths() {
    let (project, _dir, paths) = build(
        "signed_all",
        &[
            ("project.dto.ts", PROJECT_DTO),
            ("books.controller.ts", &signed_controller()),
        ],
    );
    let mut config = Config::default();
    config.interceptors.insert(
        "SigningInterceptor".to_string(),
        crate::config::InterceptorConfig {
            ignore: false,
            request_body: None,
            response: Some(crate::config::ResponseOverride {
                when_path_ends_with: None,
                schema: json!({ "type": "string" }),
            }),
        },
    );
    let (routes, _components) = extract(&config, &project, &[paths[1].clone()]);
    assert_eq!(routes.len(), 2);
    for route in &routes {
        let resp = route.response.as_ref().expect("response schema");
        assert_eq!(resp.get("type").and_then(|v| v.as_str()), Some("string"));
    }
}

// A generic interceptor whose `Out` nests a generic element type and reshapes
// it with `Omit` — the multi-status pattern. `NestInterceptor<T[],
// Envelope<Omit<T, 'validity'>>>` must instantiate `Envelope`/`Element` with
// the bound element type per route (not collapse onto a shared component) and
// apply the `Omit`.
const MULTISTATUS_DTS: &str = r#"
    export interface Base { validity: boolean; }
    export interface Element<T> {
        status: number;
        resource: T;
    }
    export interface Envelope<T> {
        elements: Element<T>[];
        total: number;
    }
    export declare class MultiStatusInterceptor<T extends Base>
        implements NestInterceptor<T[], Envelope<Omit<T, 'validity'>>> {
        intercept(): unknown;
    }
"#;

const WIDGET_DTO: &str = "export class Widget { id: string; validity: boolean; }";

fn multistatus_controller() -> String {
    r#"
        import { MultiStatusInterceptor } from './multistatus';
        import { Widget } from './widget.dto';

        @Controller('widgets')
        export class WidgetsController {
            @Post()
            @UseInterceptors(MultiStatusInterceptor)
            public async post(): Promise<Widget[]> {
                return null as any;
            }
        }
    "#
    .to_string()
}

#[test]
fn generic_interceptor_instantiates_nested_element_type() {
    let (project, _dir, paths) = build(
        "multistatus",
        &[
            ("multistatus.d.ts", MULTISTATUS_DTS),
            ("widget.dto.ts", WIDGET_DTO),
            ("widgets.controller.ts", &multistatus_controller()),
        ],
    );
    let config = Config::default();
    let (routes, components) = extract(&config, &project, &[paths[2].clone()]);

    let route = routes.iter().find(|r| r.path == "/widgets").unwrap();
    let resp = route.response.as_ref().expect("response schema");

    // The envelope shape is present: elements[].resource is the bound element
    // type with the interceptor's `Omit<T, 'validity'>` applied.
    let resource = &resp["properties"]["elements"]["items"]["properties"]["resource"];
    assert!(
        resource["properties"].get("id").is_some(),
        "element resource keeps `id`"
    );
    assert!(
        resource["properties"].get("validity").is_none(),
        "Omit strips `validity` from the element resource"
    );

    // Generic wrappers are inlined per route, never emitted as shared
    // components (which would collide across controllers with a different T).
    assert!(!components.schemas.contains_key("Envelope"));
    assert!(!components.schemas.contains_key("Element"));
}

#[test]
fn chained_interceptor_bindings_keep_the_earlier_scope() {
    let (project, _dir, paths) = build(
        "chained",
        &[
            (
                "interceptors.ts",
                "export interface Box<A> { items: A[]; }\n\
                 export class Boxing<A> implements NestInterceptor<A[], Box<A>> {}\n\
                 export class Unboxing<B> implements NestInterceptor<Box<B>, { value: B }> {}",
            ),
            (
                "books.controller.ts",
                r#"
                import { Boxing, Unboxing } from './interceptors';
                @Controller('books')
                export class BooksController {
                    @Get()
                    @UseInterceptors(Boxing, Unboxing)
                    public list(): (string | undefined)[] { return []; }
                }
                "#,
            ),
        ],
    );
    let (routes, _) = extract(&Config::default(), &project, &[paths[1].clone()]);
    let resp = routes[0].response.as_ref().expect("response schema");
    assert_eq!(
        resp["properties"]["value"],
        json!({"type": "string"}),
        "got {resp}"
    );
    assert!(resp.get("required").is_none(), "got {resp}");
}

#[test]
fn a_controller_alias_named_like_the_type_parameter_stays_optional() {
    let (project, _dir, paths) = build(
        "alias-shadow",
        &[
            (
                "wrap.interceptor.ts",
                "export class WrapInterceptor<Item> implements NestInterceptor<Item[], { value: Item }> {}",
            ),
            (
                "books.controller.ts",
                r#"
                import { WrapInterceptor } from './wrap.interceptor';
                type Item = string | undefined;
                @Controller('books')
                export class BooksController {
                    @Get()
                    @UseInterceptors(WrapInterceptor)
                    public find(): Item[] { return []; }
                }
                "#,
            ),
        ],
    );
    let (routes, components) = extract(&Config::default(), &project, &[paths[1].clone()]);
    let resp = routes[0].response.as_ref().expect("response schema");
    assert_eq!(
        resp["properties"]["value"],
        json!({"$ref": "#/components/schemas/Item"}),
        "got {resp}"
    );
    assert_eq!(components.schemas["Item"], json!({"type": "string"}));
    assert!(resp.get("required").is_none(), "got {resp}");
}

#[test]
fn a_later_interceptor_ignores_bindings_it_does_not_follow() {
    let (project, _dir, paths) = build(
        "reset",
        &[
            (
                "boxing.ts",
                "export interface Box<A> { items: A[]; }\n\
                 export class Boxing<Item> implements NestInterceptor<Item, Box<Item>> {}\n\
                 export class Unboxing<U> implements NestInterceptor<Box<U>, { value: U }> {}",
            ),
            (
                "reset.ts",
                "import { Box } from './boxing';\n\
                 export class Item { id: string; }\n\
                 export class Reset implements NestInterceptor<unknown, Box<Item>> {}",
            ),
            (
                "books.controller.ts",
                r#"
                import { Boxing, Unboxing } from './boxing';
                import { Reset } from './reset';
                @Controller('books')
                export class BooksController {
                    @Get()
                    @UseInterceptors(Boxing, Reset, Unboxing)
                    public list(): string { return ''; }
                }
                "#,
            ),
        ],
    );
    let (routes, _) = extract(&Config::default(), &project, &[paths[2].clone()]);
    let resp = routes[0].response.as_ref().expect("response schema");
    assert_eq!(
        resp["properties"]["value"],
        json!({"$ref": "#/components/schemas/Item"}),
        "got {resp}"
    );
}

#[test]
fn single_or_array_body_is_an_any_of() {
    // An unresolved or unconstrained element also matches the array branch,
    // which `oneOf` would reject.
    let mut config = Config::default();
    config.interceptors.insert(
        "BulkInterceptor".into(),
        crate::config::InterceptorConfig {
            request_body: Some(RequestBodyTransform::SingleOrArray),
            ..Default::default()
        },
    );
    let item = json!({ "x-unresolved": "Item" });
    let mut body = RequestBody {
        schema: item.clone(),
        required: true,
        description: None,
        media_type: "application/json",
    };
    request_body_transform(&config, &["BulkInterceptor".into()], &mut body);
    assert_eq!(
        body.schema,
        json!({ "anyOf": [item.clone(), { "type": "array", "items": item }] })
    );
}

const ENVELOPE_DTS: &str = r#"
    export interface Envelope<D> { data: D; requestId: string; }
    export declare class StampInterceptor implements NestInterceptor<unknown, Envelope<string>> {
        intercept(): unknown;
    }
    export declare class AnyInterceptor implements NestInterceptor<any, Envelope<number>> {
        intercept(): unknown;
    }
    export declare class ConstInterceptor<T> implements NestInterceptor<T, Envelope<boolean>> {
        intercept(): unknown;
    }
    export declare class WrapInterceptor<T> implements NestInterceptor<T, Envelope<T>> {
        intercept(): unknown;
    }
    export declare class UnboundInterceptor<T> implements NestInterceptor<unknown, Envelope<T>> {
        intercept(): unknown;
    }
"#;

fn envelope_routes(name: &str) -> Vec<Route> {
    let controller = r#"
        import { StampInterceptor, AnyInterceptor, ConstInterceptor, WrapInterceptor, UnboundInterceptor } from './envelope';
        export class Item { id: string; }
        @Controller('items')
        export class ItemsController {
            @Get('stamped') @UseInterceptors(StampInterceptor) stamped(): Item { return null as any; }
            @Get('any') @UseInterceptors(AnyInterceptor) any(): Promise<Item> { return null as any; }
            @Get('bare') @UseInterceptors(StampInterceptor) bare() { return null; }
            @Get('const') @UseInterceptors(ConstInterceptor) constant() { return null; }
            @Get('wrapped') @UseInterceptors(WrapInterceptor) wrapped() { return null; }
            @Get('unbound') @UseInterceptors(UnboundInterceptor) unbound(): Item { return null as any; }
        }
    "#;
    let (project, _dir, paths) = build(
        name,
        &[
            ("envelope.d.ts", ENVELOPE_DTS),
            ("items.controller.ts", controller),
        ],
    );
    extract(&Config::default(), &project, &[paths[1].clone()]).0
}

#[test]
fn an_unknown_or_any_input_matches_every_return_type() {
    let routes = envelope_routes("wildcard");
    let data = |path: &str| {
        let r = routes.iter().find(|r| r.path == path).unwrap();
        r.response.as_ref().map(|s| s["properties"]["data"].clone())
    };
    assert_eq!(data("/items/stamped"), Some(json!({"type": "string"})));
    assert_eq!(data("/items/any"), Some(json!({"type": "number"})));
    // `T` is bound by nothing, so the declared type stays.
    let unbound = routes.iter().find(|r| r.path == "/items/unbound").unwrap();
    assert_eq!(
        unbound.response,
        Some(json!({"$ref": "#/components/schemas/Item"}))
    );
}

#[test]
fn an_unannotated_handler_takes_an_output_independent_of_its_input() {
    let routes = envelope_routes("unannotated");
    let data = |path: &str| {
        let r = routes.iter().find(|r| r.path == path).unwrap();
        r.response.as_ref().map(|s| s["properties"]["data"].clone())
    };
    assert_eq!(data("/items/bare"), Some(json!({"type": "string"})));
    assert_eq!(data("/items/const"), Some(json!({"type": "boolean"})));
    assert_eq!(data("/items/wrapped"), None);
}
