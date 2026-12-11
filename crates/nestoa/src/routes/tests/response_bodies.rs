//! Tests of void, keyword and pass-through response bodies and untyped handlers.

use super::*;

#[test]
fn an_aliased_void_interceptor_output_leaves_no_body() {
    let doc = document(
        "interceptor-void-alias",
        r#"
        export class Book { title: string; }
        type NoContent = void;
        class MuteInterceptor implements NestInterceptor<unknown, NoContent> {}
        @Controller('books')
        export class BooksController {
            @Get() @UseInterceptors(MuteInterceptor) list(): Book { return null as any; }
        }
        "#,
    );
    assert_eq!(
        doc["paths"]["/books"]["get"]["responses"]["200"],
        json!({"description": "OK"})
    );
}

#[test]
fn a_void_alias_wrapped_in_an_interceptor_output_leaves_no_body() {
    let doc = document(
        "interceptor-wrapped-void-alias",
        r#"
        export class Book { title: string; }
        type NoContent = void;
        class MuteInterceptor implements NestInterceptor<unknown, Observable<NoContent>> {}
        @Controller('books')
        export class BooksController {
            @Get() @UseInterceptors(MuteInterceptor) list(): Book { return null as any; }
        }
        "#,
    );
    assert_eq!(doc["components"]["schemas"].get("NoContent"), None);
    assert_eq!(
        doc["paths"]["/books"]["get"]["responses"]["200"],
        json!({"description": "OK"})
    );
}

#[test]
fn keyword_aliases_leave_no_body_and_no_component() {
    let doc = document(
        "keyword-aliases",
        r#"
        type Missing = undefined;
        type Nothing = never;
        @Controller('books')
        export class BooksController {
            @Get('missing') missing(): Promise<Missing> { return null as any; }
            @Get('nothing') nothing(): Nothing { throw new Error(); }
            @Post() create(@Body() body: Missing, @Query('q') q?: Missing): void {}
        }
        "#,
    );
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    assert!(!schemas.contains_key("Missing") && !schemas.contains_key("Nothing"));
    for path in ["/books/missing", "/books/nothing"] {
        assert_eq!(
            doc["paths"][path]["get"]["responses"]["200"],
            json!({"description": "OK"}),
            "{path}"
        );
    }
    let create = &doc["paths"]["/books"]["post"];
    assert_eq!(
        create["requestBody"]["content"]["application/json"]["schema"],
        json!({})
    );
    assert_eq!(create["parameters"][0]["schema"], json!({}));
}

#[test]
fn pass_through_interceptors_keep_the_payload() {
    let doc = document(
        "interceptor-chain",
        r#"
        export class Book { title: string; }
        interface Envelope<D> { data: D; }
        class StampInterceptor implements NestInterceptor<unknown, Envelope<string>> {}
        class LoggingInterceptor implements NestInterceptor<any, any> {}
        class TraceInterceptor implements NestInterceptor<unknown, Observable<unknown>> {}
        class DeferInterceptor<T> implements NestInterceptor<T, Observable<T>> {}
        @Controller('books')
        export class BooksController {
            @Get() @UseInterceptors(StampInterceptor, LoggingInterceptor, TraceInterceptor)
            list(): Book { return null as any; }
            @Get('export') @UseInterceptors(DeferInterceptor)
            export(): StreamableFile { return null as any; }
        }
        "#,
    );
    let content = |path: &str| doc["paths"][path]["get"]["responses"]["200"]["content"].clone();
    assert_eq!(
        content("/books")["application/json"]["schema"]["properties"]["data"],
        json!({"type": "string"})
    );
    assert_eq!(
        content("/books/export"),
        json!({"application/octet-stream": {"schema": {"type": "string", "format": "binary"}}})
    );
}

#[test]
fn a_ref_inside_an_example_keeps_no_component() {
    let paths = json!({"/books": {"get": {"responses": {"200": {"content": {
        "application/json": {"schema": {"$ref": "#/components/schemas/Book"}}
    }}}}}});
    let schemas: IndexMap<String, Value> = [
        (
            "Book",
            json!({"properties": {
                "meta": {"type": "object", "example": {"$ref": "#/components/schemas/Orphan"}},
                "example": {"$ref": "#/components/schemas/Shelf"}
            }, "dependentSchemas": {"example": {"$ref": "#/components/schemas/Author"}}}),
        ),
        ("Author", json!({"type": "object"})),
        ("Orphan", json!({"type": "object"})),
        ("Shelf", json!({"type": "object"})),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let mut reachable: Vec<_> = reachable_schemas(paths.as_object().unwrap(), &schemas)
        .into_iter()
        .collect();
    reachable.sort();
    assert_eq!(reachable, ["Author", "Book", "Shelf"]);
}

#[test]
fn a_handler_returning_an_untyped_value_is_warned() {
    crate::diag::take_warnings();
    let doc = document(
        "untyped-return",
        r#"
        @Controller('books')
        export class BooksController {
            constructor(private readonly books: BooksService) {}
            @Get(':id') async findOne(@Param('id') id: string) {
                if (!id) { return; }
                return this.books.findOne(id);
            }
            @Get() list() { return []; }
            @Get('raw') raw(@Res({ passthrough: true }) res: Response) { return []; }
        }
        "#,
    );
    assert_eq!(
        doc["paths"]["/books/{id}"]["get"]["responses"]["200"],
        json!({"description": "OK"})
    );
    assert_eq!(
        crate::diag::take_warnings(),
        [
            "BooksController.findOne: no return type; its response body is left undocumented",
            "BooksController.list: no return type; its response body is left undocumented",
            "BooksController.raw: no return type; its response body is left undocumented",
        ]
    );
}

#[test]
fn a_handler_without_a_documentable_body_is_not_warned() {
    crate::diag::take_warnings();
    document(
        "untyped-no-body",
        r#"
        class MuteInterceptor implements NestInterceptor<unknown, void> {}
        class StampInterceptor implements NestInterceptor<unknown, { stamp: string }> {}
        @Controller('books')
        export class BooksController {
            @Get('muted') @UseInterceptors(MuteInterceptor) muted() { return this.books.one(); }
            @Get('stamped') @UseInterceptors(StampInterceptor) stamped() { return this.books.one(); }
            @Post() create() { this.books.create(); }
            @Put() replace() { return; }
            @Patch() update() { return undefined; }
            @Patch('quiet') quiet() { return (undefined); }
            @Head() exists() { return this.books.exists(); }
            @Get('sent') sent(@Res() res: Response) { return res.json([]); }
            @Get('streamed') streamed(@Response({ passthrough: false }) res: Response) {
                return res.json([]);
            }
            @Delete() remove() { return void this.books.remove(); }
            @Get('later') later() {
                const run = () => { return 1; };
                setTimeout(function () { return 2; });
                const box = { get size() { return 3; } };
                return void new (class { get x() { return 4; } })();
            }
            @Post('archive') @HttpCode(204) archive() { return this.books.archive(); }
            @Get('docs') @Redirect('/') docs() { return { url: '/x' }; }
            @Sse('events') events() { return this.books.events(); }
            @Get('typed') typed(): Book { return this.books.one(); }
            /**
             * @route-mapping {
             *   'mapped': Book
             * }
             */
            @Get('mapped') mapped() { return this.books.one(); }
        }
        "#,
    );
    assert_eq!(crate::diag::take_warnings(), Vec::<String>::new());
}
