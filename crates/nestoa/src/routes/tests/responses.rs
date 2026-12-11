//! Tests of route-mapped, redirect, SSE and bodiless responses and media types.

use super::*;

#[test]
fn route_mapping_gives_each_sibling_path_its_own_response() {
    let controller = r#"
        import { Cat } from './cat.dto';
        import { Dog } from './dog.dto';

        @Controller('pets')
        export class PetsController {
            /**
             * Find a pet detail by kind
             * @route-mapping{
             * 'cats': Cat
             * 'dogs': Dog
             * }
             */
            @Get([':id/cats', ':id/dogs'])
            public async findDetail(): Promise<Cat | Dog> {
                return null as any;
            }
        }
    "#;
    let (routes, components) = extract_from(
        "per-path",
        &[
            ("cat.dto.ts", "export class Cat { meow: boolean; }"),
            ("dog.dto.ts", "export class Dog { bark: boolean; }"),
            ("pets.controller.ts", controller),
        ],
        "pets.controller.ts",
    );

    let cats = routes.iter().find(|r| r.path.ends_with("/cats")).unwrap();
    let dogs = routes.iter().find(|r| r.path.ends_with("/dogs")).unwrap();

    // Each path carries its mapped type as a $ref, not the declared union.
    assert_eq!(
        cats.response
            .as_ref()
            .and_then(|r| r.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/Cat")
    );
    assert_eq!(
        dogs.response
            .as_ref()
            .and_then(|r| r.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/Dog")
    );
    assert!(components.schemas.contains_key("Cat"));
    assert!(components.schemas.contains_key("Dog"));
}

#[test]
fn a_bodyless_route_mapping_or_interceptor_output_leaves_no_body() {
    let doc = document(
        "bodyless-overrides",
        r#"
        export class Book { title: string; }
        type NoContent = void;
        class PassInterceptor<T> implements NestInterceptor<T, Observable<T>> {}
        class NeverInterceptor implements NestInterceptor<unknown, never> {}
        @Controller('books')
        export class BooksController {
            /**
             * @route-mapping{
             * 'empty': NoContent
             * }
             */
            @Get([':id/empty', ':id/full'])
            find(): Book { return null as any; }
            @Get('fail') @UseInterceptors(PassInterceptor) fail(): never { throw new Error(); }
            @Get('gone') @UseInterceptors(NeverInterceptor) gone(): Book { return null as any; }
        }
        "#,
    );
    for path in ["/books/{id}/empty", "/books/fail", "/books/gone"] {
        assert_eq!(
            doc["paths"][path]["get"]["responses"]["200"],
            json!({"description": "OK"}),
            "{path}"
        );
    }
    assert_eq!(
        doc["paths"]["/books/{id}/full"]["get"]["responses"]["200"]["content"]["application/json"]
            ["schema"],
        json!({"$ref": "#/components/schemas/Book"})
    );
}

#[test]
fn route_mapping_unmatched_path_falls_back_to_declared_type() {
    // The mapping only covers `/cats`; the `/dogs` sibling has no entry and
    // must keep the handler's declared return type.
    let controller = r#"
        import { Cat } from './cat.dto';

        @Controller('pets')
        export class PetsController {
            /**
             * @route-mapping{
             * 'cats': Cat
             * }
             */
            @Get([':id/cats', ':id/dogs'])
            public async findDetail(): Promise<Cat> {
                return null as any;
            }
        }
    "#;
    let (routes, _components) = extract_from(
        "fallback",
        &[
            ("cat.dto.ts", "export class Cat { meow: boolean; }"),
            ("pets.controller.ts", controller),
        ],
        "pets.controller.ts",
    );
    let cats = routes.iter().find(|r| r.path.ends_with("/cats")).unwrap();
    let dogs = routes.iter().find(|r| r.path.ends_with("/dogs")).unwrap();
    // Both resolve to Cat here (declared type is Cat), but via different
    // routes: cats via the mapping, dogs via the declared return type.
    assert_eq!(
        cats.response
            .as_ref()
            .and_then(|r| r.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/Cat")
    );
    assert_eq!(
        dogs.response
            .as_ref()
            .and_then(|r| r.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/Cat")
    );
}

#[test]
fn redirect_answers_with_its_status_and_no_content() {
    let doc = document(
        "redirect",
        r#"
        import { HttpStatus } from '@nestjs/common';
        const MOVED = 301;
        @Controller('links')
        export class LinksController {
            @Get('docs') @Redirect('https://docs.example.com', MOVED) docs(): void {}
            @Get('home') @Redirect('/') home(): void {}
            @Get('stacked') @Redirect('/a', 301) @Redirect('/b', 307) stacked(): void {}
            @Get('next') @HttpCode(200) @Redirect('/new', HttpStatus.TEMPORARY_REDIRECT)
            next(): { url: string } { return { url: '/x' }; }
        }
        "#,
    );
    for (path, code) in [
        ("/links/docs", "301"),
        ("/links/home", "302"),
        ("/links/next", "307"),
        ("/links/stacked", "301"),
    ] {
        assert_eq!(status_codes(&doc, path, "get"), [code, "401"], "{path}");
        let success = &doc["paths"][path]["get"]["responses"][code];
        assert!(success.get("content").is_none(), "{path}: {success}");
        assert_eq!(
            success["headers"]["Location"]["schema"],
            json!({"type": "string"})
        );
    }
}

#[test]
fn sse_is_a_get_streaming_events() {
    let doc = document(
        "sse",
        r#"
        @Controller('feed')
        export class FeedController {
            @Sse('events') events(): Observable<MessageEvent> { return null as any; }
        }
        "#,
    );
    assert_eq!(
        doc["paths"]["/feed/events"]["get"]["responses"]["200"]["content"],
        json!({"text/event-stream": {"schema": {"type": "string"}}})
    );
}

#[test]
fn files_and_content_type_headers_set_the_media_type() {
    let doc = document(
        "streamable",
        r#"
        import { StreamableFile as Download } from '@nestjs/common';
        @Controller('books')
        export class BooksController {
            @Get('export') export(): StreamableFile { return null as any; }
            @Get('download') download(): Download { return null as any; }
            @Get('cover') @Header('Content-Type', 'image/png')
            cover(): Promise<StreamableFile> { return null as any; }
            @Get('csv') @Header('content-type', 'text/csv') csv(): string { return ''; }
            @Get('etag') @Header('ETag', 'x') etag(): string { return ''; }
        }
        "#,
    );
    let content = |path: &str| doc["paths"][path]["get"]["responses"]["200"]["content"].clone();
    let binary = json!({"type": "string", "format": "binary"});
    assert_eq!(
        content("/books/export"),
        json!({"application/octet-stream": {"schema": binary}})
    );
    assert_eq!(
        content("/books/download"),
        json!({"application/octet-stream": {"schema": binary}})
    );
    assert_eq!(
        content("/books/cover"),
        json!({"image/png": {"schema": binary}})
    );
    assert_eq!(
        content("/books/csv"),
        json!({"text/csv": {"schema": {"type": "string"}}})
    );
    assert_eq!(
        content("/books/etag"),
        json!({"application/json": {"schema": {"type": "string"}}})
    );
}

#[test]
fn bodiless_statuses_have_no_content() {
    let doc = document(
        "no-content",
        r#"
        import { HttpStatus } from '@nestjs/common';
        export class Book { title: string; }
        @Controller('books')
        export class BooksController {
            @Post('archive') @HttpCode(204) archive(): Book { return null as any; }
            @Get('cached') @HttpCode(HttpStatus.NOT_MODIFIED) cached(): Book { return null as any; }
        }
        "#,
    );
    assert_eq!(
        doc["paths"]["/books/archive"]["post"]["responses"]["204"],
        json!({"description": "No Content"})
    );
    assert_eq!(
        doc["paths"]["/books/cached"]["get"]["responses"]["304"],
        json!({"description": "Not Modified"})
    );
    assert!(
        doc.get("components")
            .and_then(|c| c["schemas"].get("Book"))
            .is_none()
    );
}

#[test]
fn response_media_types_follow_nest_and_the_final_schema() {
    let mut config = Config::default();
    config.interceptors.insert(
        "SigningInterceptor".into(),
        crate::config::InterceptorConfig {
            response: Some(crate::config::ResponseOverride {
                when_path_ends_with: Some("/signed".into()),
                schema: json!({"type": "object"}),
            }),
            ..Default::default()
        },
    );
    let doc = document_with(
        "media-types",
        r#"
        import * as Common from '@nestjs/common';
        import { StreamableFile as Foreign } from '@acme/files';
        @Controller('books')
        export class BooksController {
            @Get('csv')
            @Header('Content-Type', 'text/csv')
            @Header('Content-Type', 'application/json')
            csv(): string { return ''; }

            @Get([':id', ':id/signed']) @UseInterceptors(SigningInterceptor)
            file(): StreamableFile { return null as any; }

            @Get('qualified') qualified(): Common.StreamableFile { return null as any; }
            @Get('foreign') foreign(): Foreign { return null as any; }
        }
        "#,
        config,
    );
    let content = |path: &str| doc["paths"][path]["get"]["responses"]["200"]["content"].clone();
    let keys = |path: &str| -> Vec<String> {
        content(path).as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(keys("/books/csv"), ["text/csv"]);
    assert_eq!(keys("/books/{id}"), ["application/octet-stream"]);
    assert_eq!(
        content("/books/{id}/signed"),
        json!({"application/json": {"schema": {"type": "object"}}})
    );
    assert_eq!(keys("/books/qualified"), ["application/octet-stream"]);
    assert_eq!(keys("/books/foreign"), ["application/json"]);
}

#[test]
fn sse_streams_with_200_under_any_stacking() {
    let doc = document(
        "sse-stacked",
        r#"
        @Controller('feed')
        export class FeedController {
            @Get('events') @Sse() events(): Observable<MessageEvent> { return null as any; }
            @Sse('quiet') @HttpCode(204) quiet(): Observable<MessageEvent> { return null as any; }
        }
        "#,
    );
    let stream = json!({"description": "OK", "content": {"text/event-stream": {"schema": {"type": "string"}}}});
    for path in ["/feed/events", "/feed/quiet"] {
        assert_eq!(
            doc["paths"][path]["get"]["responses"]["200"], stream,
            "{path}"
        );
    }
}
