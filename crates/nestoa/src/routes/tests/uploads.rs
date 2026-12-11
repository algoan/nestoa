//! Tests of file uploads, upload interceptors and streamable files.

use super::*;

#[test]
fn a_project_streamable_file_is_a_json_schema() {
    let doc = document(
        "streamable-shadow",
        r#"
        class StreamableFile { name: string; }
        @Controller('books')
        export class BooksController {
            @Get('export') export(): StreamableFile { return null as any; }
        }
        "#,
    );
    assert_eq!(
        doc["paths"]["/books/export"]["get"]["responses"]["200"]["content"]["application/json"]["schema"],
        json!({"$ref": "#/components/schemas/StreamableFile"})
    );
}

#[test]
fn file_uploads_are_multipart_bodies() {
    let doc = document(
        "uploads",
        r#"
        export class CoverDto { title: string; }
        @Controller('books')
        export class BooksController {
            @Post('cover') @UseInterceptors(FileInterceptor('cover'))
            cover(@UploadedFile() cover: Express.Multer.File, @Body() dto: CoverDto): void {}

            @Post('photos') @UseInterceptors(FilesInterceptor('photos', 5))
            photos(@UploadedFiles() photos?: Express.Multer.File[]): void {}

            @Post('scan')
            @UseInterceptors(FileFieldsInterceptor([{ name: 'front', maxCount: 1 }, { name: 'back' }]))
            scan(@UploadedFiles() files: { front?: Express.Multer.File[] }, @Body('note') note: string): void {}

            @Post('any') @UseInterceptors(AnyFilesInterceptor())
            any(@UploadedFiles() files: Express.Multer.File[]): void {}
        }
        "#,
    );
    let body = |path: &str| doc["paths"][path]["post"]["requestBody"].clone();
    let binary = json!({"type": "string", "format": "binary"});
    assert_eq!(
        body("/books/cover"),
        json!({"required": true, "content": {"multipart/form-data": {"schema": {"allOf": [
            {"$ref": "#/components/schemas/CoverDto"},
            {"type": "object", "properties": {"cover": binary}, "required": ["cover"]},
        ]}}}})
    );
    assert_eq!(
        body("/books/photos"),
        json!({"required": false, "content": {"multipart/form-data": {"schema": {
            "type": "object",
            "properties": {"photos": {"type": "array", "items": binary, "maxItems": 5}},
        }}}})
    );
    assert_eq!(
        body("/books/scan")["content"]["multipart/form-data"]["schema"],
        json!({
            "type": "object",
            "properties": {
                "note": {"type": "string"},
                "front": {"type": "array", "items": binary, "maxItems": 1},
                "back": {"type": "array", "items": binary},
            },
            "required": ["note"],
        })
    );
    assert_eq!(
        body("/books/any")["content"]["multipart/form-data"]["schema"],
        json!({"type": "object", "additionalProperties": binary})
    );
    // Only a `@Body` is validated.
    assert_eq!(status_codes(&doc, "/books/photos", "post"), ["201", "401"]);
    assert_eq!(
        status_codes(&doc, "/books/cover", "post"),
        ["201", "400", "401"]
    );
}

#[test]
fn an_interceptor_wrapping_a_file_gives_a_json_response() {
    let doc = document(
        "streamable-wrapped",
        r#"
        interface Envelope<D> { data: D; }
        class StampInterceptor implements NestInterceptor<unknown, Envelope<string>> {}
        @Controller('books')
        export class BooksController {
            @Get('export') @UseInterceptors(StampInterceptor)
            export(): StreamableFile { return null as any; }
        }
        "#,
    );
    let content = &doc["paths"]["/books/export"]["get"]["responses"]["200"]["content"];
    assert_eq!(
        content["application/json"]["schema"]["properties"]["data"],
        json!({"type": "string"}),
        "{content}"
    );
}

#[test]
fn aliased_and_any_file_uploads_keep_their_files() {
    let doc = document(
        "uploads-aliased",
        r#"
        import { FileInterceptor as Upload, AnyFilesInterceptor } from '@nestjs/platform-express';
        export class Base { owner: string; }
        export class CoverDto extends Base { title: string; }
        @Controller('books')
        export class BooksController {
            @Post('cover') @UseInterceptors(Upload('cover'))
            cover(@UploadedFile() cover: Express.Multer.File): void {}

            @Post('any') @UseInterceptors(AnyFilesInterceptor())
            any(@Body() dto: CoverDto): void {}
        }
        "#,
    );
    let schema = |path: &str| {
        doc["paths"][path]["post"]["requestBody"]["content"]["multipart/form-data"]["schema"]
            .clone()
    };
    let binary = json!({"type": "string", "format": "binary"});
    assert_eq!(
        schema("/books/cover"),
        json!({"type": "object", "properties": {"cover": binary}, "required": ["cover"]})
    );
    assert_eq!(
        schema("/books/any"),
        json!({"allOf": [
            {"$ref": "#/components/schemas/CoverDto"},
            {"type": "object", "properties": {"owner": {}, "title": {}}, "additionalProperties": binary},
        ]})
    );
}

#[test]
fn only_nest_upload_interceptors_make_a_multipart_body() {
    crate::diag::take_warnings();
    let doc = document(
        "uploads-origin",
        r#"
        import { FileInterceptor } from '@acme/uploads';
        import { FileFieldsInterceptor } from '@nestjs/platform-express';
        const FIELDS = [{ name: 'front' }];
        @Controller('books')
        export class BooksController {
            @Post('foreign') @UseInterceptors(FileInterceptor('cover')) foreign(): void {}
            @Post('fields') @UseInterceptors(FileFieldsInterceptor(FIELDS)) fields(): void {}
        }
        "#,
    );
    assert!(
        doc["paths"]["/books/foreign"]["post"]
            .get("requestBody")
            .is_none()
    );
    assert_eq!(
        doc["paths"]["/books/fields"]["post"]["requestBody"]["content"],
        json!({"multipart/form-data": {"schema": {"type": "object"}}})
    );
    let warnings = crate::diag::take_warnings();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("cannot read the fields of FileFieldsInterceptor")),
        "{warnings:?}"
    );
}

#[test]
fn interceptors_passing_a_file_or_no_body_through_are_followed() {
    let doc = document(
        "interceptor-outputs",
        r#"
        export class Book { title: string; }
        class PassInterceptor<T> implements NestInterceptor<T, T> {}
        class DownloadInterceptor implements NestInterceptor<unknown, StreamableFile> {}
        class MuteInterceptor implements NestInterceptor<unknown, void> {}
        @Controller('books')
        export class BooksController {
            @Get('logged') @UseInterceptors(PassInterceptor)
            logged(): StreamableFile { return null as any; }
            @Get('download') @UseInterceptors(DownloadInterceptor)
            download(): Book { return null as any; }
            @Get('muted') @UseInterceptors(MuteInterceptor)
            muted(): Book { return null as any; }
        }
        "#,
    );
    let success = |path: &str| doc["paths"][path]["get"]["responses"]["200"].clone();
    let binary =
        json!({"application/octet-stream": {"schema": {"type": "string", "format": "binary"}}});
    assert_eq!(success("/books/logged")["content"], binary);
    assert_eq!(success("/books/download")["content"], binary);
    assert_eq!(success("/books/muted"), json!({"description": "OK"}));
}

#[test]
fn a_local_upload_factory_is_not_nests() {
    let doc = document(
        "uploads-local",
        r#"
        const FileInterceptor = (field: string) => AuditInterceptor;
        @Controller('books')
        export class BooksController {
            @Post() @UseInterceptors(FileInterceptor('cover')) create(): void {}
        }
        "#,
    );
    assert!(
        doc["paths"]["/books"]["post"].get("requestBody").is_none(),
        "{doc}"
    );
}

#[test]
fn any_files_beside_a_dictionary_body_keep_its_values() {
    let doc = document(
        "uploads-dictionary",
        r#"
        @Controller('books')
        export class BooksController {
            @Post() @UseInterceptors(AnyFilesInterceptor())
            create(@Body() fields: Record<string, number>): void {}
        }
        "#,
    );
    assert_eq!(
        doc["paths"]["/books"]["post"]["requestBody"]["content"]["multipart/form-data"]["schema"]["additionalProperties"],
        json!({"anyOf": [{"type": "number"}, {"type": "string", "format": "binary"}]})
    );
}
