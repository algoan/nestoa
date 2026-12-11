//! Tests of pipes, parameter names and object, aliased and body parameters.

use super::*;

#[test]
fn pipes_shape_the_parameter() {
    let routes = extract_routes(
        "pipes",
        r#"
        import { ParseIntPipe as IntPipe, DefaultValuePipe as Default } from '@nestjs/common';
        const BAD = 'x';
        const TRUE = true;
        const ON = TRUE;
        const PIPE_OPTIONS = { optional: true };
        const ON_OPTIONS = { optional: ON };
        export type Count = number;
        @Controller('items')
        export class ItemsController {
            @Get(':id')
            list(
                @Param('id', ParseUUIDPipe) id: string,
                @Query('page', new DefaultValuePipe(1), ParseIntPipe) page: number,
                @Query('ratio', new ParseFloatPipe({ optional: true })) ratio: number,
                @Query('all', ParseBoolPipe) all: string,
                @Query('sort', new DefaultValuePipe('asc')) sort: string,
                @Query('late', ParseIntPipe, new DefaultValuePipe(1)) late: number,
                @Query('marked', ParseIntPipe) marked?: number,
                @Query('chain', new ParseIntPipe({ optional: true }), ParseIntPipe) chain: number,
                @Query('text', new DefaultValuePipe('2'), ParseIntPipe) text: number,
                @Query('bad', new DefaultValuePipe('x'), ParseIntPipe) bad: number,
                @Query('dynamic', new DefaultValuePipe(DEFAULT_PAGE)) dynamic: number,
                @Query('unknown', new DefaultValuePipe(DEFAULT_PAGE), ParseIntPipe) unknown: number,
                @Query('known', new DefaultValuePipe(BAD), ParseIntPipe) known: number,
                @Query('alias', new DefaultValuePipe(3)) alias: Count,
                @Query('before', new ParseIntPipe({ optional: true }), new DefaultValuePipe('1')) before: number,
                @Query('typed', new ParseIntPipe({ optional: true }), new DefaultValuePipe(1)) typed: number,
                @Query('qualified', Common.ParseIntPipe) qualified: string,
                @Query('flag', new DefaultValuePipe(ON), ParseBoolPipe) flag: boolean,
                @Query('nan', new DefaultValuePipe('NaN'), ParseFloatPipe) nan: number,
                @Query('asserted', new DefaultValuePipe(true as const), ParseBoolPipe) asserted: boolean,
                @Query('wrapped', new ParseIntPipe({ optional: true } as const)) wrapped: number,
                @Query('aliased', new Default(5), IntPipe) aliased: number,
                @Query('held', new ParseIntPipe(PIPE_OPTIONS)) held: number,
                @Query('held_flag', new ParseIntPipe(ON_OPTIONS)) heldFlag: number,
            ) {}
        }
        "#,
    );
    let params: Vec<String> = find(&routes, HttpMethod::Get, "/items/{id}")
        .parameters
        .iter()
        .map(|p| format!("{} {} {}", p.name, p.required, p.schema))
        .collect();
    assert_eq!(
        params,
        [
            r#"id true {"type":"string","format":"uuid"}"#,
            r#"page false {"type":"integer","default":1}"#,
            r#"ratio false {"type":"number"}"#,
            r#"all true {"type":"boolean"}"#,
            r#"sort false {"type":"string","default":"asc"}"#,
            r#"late true {"type":"integer"}"#,
            r#"marked true {"type":"integer"}"#,
            r#"chain true {"type":"integer"}"#,
            r#"text false {"type":"integer","default":2}"#,
            r#"bad true {"type":"integer"}"#,
            r#"dynamic false {"type":"number"}"#,
            r#"unknown true {"type":"integer"}"#,
            r#"known true {"type":"integer"}"#,
            r##"alias false {"allOf":[{"$ref":"#/components/schemas/Count"}],"default":3}"##,
            r#"before false {"type":"integer"}"#,
            r#"typed false {"type":"integer","default":1}"#,
            r#"qualified true {"type":"integer"}"#,
            r#"flag false {"type":"boolean","default":true}"#,
            r#"nan true {"type":"number"}"#,
            r#"asserted false {"type":"boolean","default":true}"#,
            r#"wrapped false {"type":"integer"}"#,
            r#"aliased false {"type":"integer","default":5}"#,
            r#"held false {"type":"integer"}"#,
            r#"held_flag false {"type":"integer"}"#,
        ]
    );
}

#[test]
fn parameter_names_from_constants() {
    crate::diag::take_warnings();
    let routes = extract_routes(
        "param-names",
        r#"
        const HEADER = 'x-request-id';
        const KEYS = { PAGE: 'page' };
        @Controller('items')
        export class ItemsController {
            @Get()
            list(
                @Headers(HEADER) id: string,
                @Query(KEYS.PAGE) page: string,
                @Query(new ValidationPipe()) all: { q: string },
                @Query(undefined, ValidationPipe) skipped: { r: string },
                @Query(UNKNOWN) lost: string,
                @Query(getKey()) computed: string,
            ) {}
        }
        "#,
    );
    let names: Vec<&str> = find(&routes, HttpMethod::Get, "/items")
        .parameters
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(names, ["x-request-id", "page", "q", "r"]);
    assert_eq!(
        crate::diag::take_warnings(),
        [
            "cannot evaluate the name UNKNOWN of @Query(…); the parameter is left out",
            "cannot evaluate the name getKey() of @Query(…); the parameter is left out"
        ]
    );
}

#[test]
fn a_parameter_read_twice_satisfies_both_declarations() {
    let routes = extract_routes(
        "merged",
        r#"
        const ParseIntPipe = 'selector';
        export type PageText = string;
        @Controller('items')
        export class ItemsController {
            @Get()
            list(
                @Query() dto: { page?: PageText },
                @Query('page', ParseFloatPipe) page: number,
                @Query('page', ParseIntPipe) again: number,
                @Query(ParseIntPipe) value: string,
            ) {}
        }
        "#,
    );
    let params: Vec<String> = find(&routes, HttpMethod::Get, "/items")
        .parameters
        .iter()
        .map(|p| format!("{} {} {}", p.name, p.required, p.schema))
        .collect();
    assert_eq!(
        params,
        [
            r#"page true {"allOf":[{"type":"number"},{"type":"integer"}]}"#,
            r#"selector true {"type":"string"}"#,
        ]
    );
}

#[test]
fn a_parameter_read_twice_is_declared_once() {
    let routes = extract_routes(
        "repeated",
        r#"
        @Controller('items')
        export class ItemsController {
            @Get()
            list(@Query('a') a: string, @Query('a') again: string, @Query('b') b: string) {}
        }
        "#,
    );
    let names: Vec<&str> = find(&routes, HttpMethod::Get, "/items")
        .parameters
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(names, ["a", "b"]);
}

#[test]
fn object_query_and_param_become_one_parameter_per_property() {
    let (routes, _) = extract_from(
        "object-params",
        &[
            (
                "dto.ts",
                "export class Paging { limit?: number; q?: string; page?: string; }\n\
                 export class ListQuery extends Paging {\n\
                   /** Free text. */\n\
                   q: string;\n\
                   page?: number;\n\
                 }",
            ),
            (
                "ctrl.ts",
                r#"
                import { ListQuery } from './dto';
                @Controller('orgs')
                export class OrgsController {
                    @Get()
                    list(@Query() query: ListQuery) {}
                    @Get(':org/items/:id')
                    get(
                        @Param() p: { org: string; id: number },
                        @Headers() all: Record<string, string>,
                        @Headers('authorization') auth: string,
                        @Headers('x-request-id') requestId: string,
                @Headers('X-Request-ID') sameHeader: string,
                    ) {}
                }
                "#,
            ),
        ],
        "ctrl.ts",
    );
    let summary = |r: &Route| -> Vec<String> {
        r.parameters
            .iter()
            .map(|p| {
                format!(
                    "{:?} {} {} {} {}",
                    p.location,
                    p.name,
                    p.required,
                    p.schema,
                    p.description.as_deref().unwrap_or("-")
                )
            })
            .collect()
    };
    assert_eq!(
        summary(find(&routes, HttpMethod::Get, "/orgs")),
        [
            r#"Query limit false {"type":"number"} -"#,
            r#"Query q true {"type":"string"} Free text."#,
            r#"Query page false {"allOf":[{"type":"string"},{"type":"number"}]} -"#,
        ]
    );
    assert_eq!(
        summary(find(&routes, HttpMethod::Get, "/orgs/{org}/items/{id}")),
        [
            r#"Path org true {"type":"string"} -"#,
            r#"Path id true {"type":"number"} -"#,
            r#"Header x-request-id true {"type":"string"} -"#,
        ]
    );
}

#[test]
fn a_decorator_alias_declares_the_query_parameters_it_reads() {
    crate::diag::take_warnings();
    let config: crate::config::Config = serde_json::from_str(
        r#"{ "decoratorAliases": { "Paginate": { "query": {
            "page": { "schema": { "type": "integer", "default": 1 } },
            "per_page": {
                "nameFrom": "perPageName",
                "schema": { "type": "integer", "default": 10 }
            },
            "sort": { "schema": { "type": "string" }, "description": "Sort order" },
            "tag": { "schema": { "type": "string" }, "required": true }
        } } } }"#,
    )
    .unwrap();
    let (routes, _) = extract_with(
        "alias-query",
        &[(
            "ctrl.ts",
            r#"
            const LIMIT = { perPageName: 'limit' } as const;
            @Controller('books')
            export class BooksController {
                @Get() list(@Query('q') q: string, @Paginate(LIMIT) p: Page) {}
                @Get('all') all(@Paginate() p: Page, @Query('tag') tag?: 'a' | 'b') {}
                @Get('raw') raw(@Paginate({ perPageName: name }) p: Page) {}
                @Get('spread') spread(@Paginate({ ...LIMIT }) p: Page) {}
                @Get('over') over(@Paginate({ perPageName: 'size', ...LIMIT }) p: Page) {}
                @Get('computed') computed(@Paginate({ [key]: 'size' }) p: Page) {}
                @Get('last') last(@Paginate({ ...LIMIT, perPageName: 'size' }) p: Page) {}
                @Get('getter') getter(
                    @Paginate({ perPageName: 'size', get perPageName() { return 'limit'; } }) p: Page,
                ) {}
            }
            "#,
        )],
        &["ctrl.ts"],
        config,
    );
    let params = |path: &str| -> Vec<(String, bool, Value, Option<String>)> {
        routes
            .iter()
            .find(|r| r.path == path)
            .unwrap()
            .parameters
            .iter()
            .map(|p| {
                assert_eq!(p.location, ParamLocation::Query);
                (
                    p.name.clone(),
                    p.required,
                    p.schema.clone(),
                    p.description.clone(),
                )
            })
            .collect()
    };
    let int = |d: i64| json!({ "type": "integer", "default": d });
    let string = json!({ "type": "string" });
    let sort = Some("Sort order".to_string());
    assert_eq!(
        params("/books"),
        [
            ("q".into(), true, string.clone(), None),
            ("page".into(), false, int(1), None),
            ("limit".into(), false, int(10), None),
            ("sort".into(), false, string.clone(), sort.clone()),
            ("tag".into(), true, string.clone(), None),
        ]
    );
    // The handler's own `@Query('tag')` comes first and is merged with the
    // declared one, which makes it required.
    let tag = &params("/books/all")[0];
    assert_eq!((tag.0.as_str(), tag.1), ("tag", true));
    assert_eq!(
        params("/books/all")[1..],
        [
            ("page".into(), false, int(1), None),
            ("per_page".into(), false, int(10), None),
            ("sort".into(), false, string.clone(), sort.clone()),
        ]
    );
    let names = |path: &str| params(path).into_iter().map(|p| p.0).collect::<Vec<_>>();
    // A spread, computed key or accessor may set the option: the name is unknown.
    for path in [
        "/books/raw",
        "/books/spread",
        "/books/over",
        "/books/computed",
        "/books/getter",
    ] {
        assert_eq!(names(path), ["page", "per_page", "sort", "tag"], "{path}");
    }
    assert_eq!(names("/books/last"), ["page", "size", "sort", "tag"]);
    assert_eq!(
        crate::diag::take_warnings(),
        ["cannot evaluate the perPageName option of @Paginate(…); the query parameter per_page keeps its name";
            5]
    );
}

#[test]
fn body_fields_form_one_object_body() {
    let routes = extract_routes(
        "body-fields",
        r#"
        export class Dto { name: string; }
        @Controller('items')
        export class ItemsController {
            /**
             * Rename
             * @param name the new name
             */
            @Put('fields')
            fields(@Body('name') name: string, @Body('age') age?: number) {}

            @Post('whole')
            whole(@Body() dto: Dto, @Body('name') name: string) {}

            @Patch('twice')
            twice(@Body('name') a: string, @Body('name') b: 'x') {}
        }
        "#,
    );
    let body = find(&routes, HttpMethod::Put, "/items/fields")
        .request_body
        .as_ref()
        .unwrap();
    assert!(body.required);
    assert_eq!(
        body.schema,
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "the new name" },
                "age": { "type": "number" },
            },
            "required": ["name"],
        })
    );
    let whole = find(&routes, HttpMethod::Post, "/items/whole")
        .request_body
        .as_ref()
        .unwrap();
    assert_eq!(whole.schema, json!({ "$ref": "#/components/schemas/Dto" }));
    let twice = find(&routes, HttpMethod::Patch, "/items/twice")
        .request_body
        .as_ref()
        .unwrap();
    assert_eq!(twice.schema["required"], json!(["name"]));
    assert_eq!(
        twice.schema["properties"]["name"],
        json!({ "allOf": [{ "type": "string" }, { "type": "string", "enum": ["x"] }] })
    );
}
