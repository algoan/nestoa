//! Tests of the payload types inferred from publish call arguments.

use super::*;

#[test]
fn literal_payloads_follow_javascript_semantics() {
    let service = "import { BookDto } from './events';\n\
        export function pick(x: string): BookDto;\n\
        export function pick(x: number): number;\n\
        export function pick(x: unknown): unknown { return x; }\n\
        export class BooksService {\n\
          constructor(private client: ClientProxy) {}\n\
          private either: BookDto | { extra: string };\n\
          private many: BookDto[];\n\
          send(book: BookDto) {\n\
            this.client.emit('array', [1, undefined, , 2]);\n\
            this.client.emit('spread', { id: 1, ...book, title: 2, extra: undefined });\n\
            this.client.emit('copy', { ...this.either });\n\
            this.client.emit('copy_array', { ...this.many });\n\
            this.client.emit('copy_undefined', { ...undefined });\n\
            this.client.emit('overloaded', pick(1));\n\
            this.client.emit('method', this.own(1));\n\
          }\n\
          own(x: string): string;\n\
          own(x: number): number;\n\
          own(x: unknown): unknown { return x; }\n\
        }";
    let (events, _) = extract(
        "literals",
        &[("events.ts", EVENTS), ("books.service.ts", service)],
        AsyncApi::default(),
    );
    let payloads: Vec<&Value> = events.iter().map(|e| &e.payload).collect();
    assert_eq!(
        payloads,
        [
            &json!({
                "type": "array",
                "items": { "anyOf": [{ "type": "number" }, { "type": "null" }] }
            }),
            &json!({
                "type": "object",
                "properties": { "id": { "type": "string" }, "title": { "type": "number" } },
                "required": ["id", "title"]
            }),
            &json!({ "anyOf": [
                { "$ref": "#/components/schemas/BookDto" },
                {
                    "type": "object",
                    "properties": { "extra": { "type": "string" } },
                    "required": ["extra"]
                }
            ] }),
            &json!({ "x-unresolved": "{ ...this.many }" }),
            &json!({ "type": "object", "maxProperties": 0 }),
            &json!({ "x-unresolved": "pick(1)" }),
            &json!({ "x-unresolved": "this.own(1)" }),
        ]
    );
}

#[test]
fn properties_that_may_be_undefined_are_optional() {
    crate::diag::take_warnings();
    let controller = "@Controller()\n\
        export class Listener {\n\
          @EventPattern(PATTERN) on(@Payload('id') id: string, @Payload('note') note: string | undefined) {}\n\
        }\n\
        const PATTERN = { cmd: 'note' };";
    let service = "export class Draft { subtitle?: string; title: string; count?: string; }\n\
        const TOPIC = 'books';\n\
        export class BooksService {\n\
          constructor(private client: ClientProxy, private events: EventsClient, private tag?: string) {}\n\
          private label?: string;\n\
          send(draft: Draft, maybe: string | undefined, note?: string) {\n\
            this.client.emit('optional', { subtitle: draft.subtitle, title: draft.title, maybe, note, label: this.label, tag: this.tag });\n\
            this.client.emit('fallback', { subtitle: 'none', count: 1, ...draft });\n\
            let later = undefined;\n\
            later = draft;\n\
            this.client.emit('reassigned', later);\n\
            this.events.publish('spread', { data: draft, ...{ data: 2 } });\n\
            this.client.send(PATTERN, 1);\n\
          }\n\
          shadowed(TOPIC: string, draft: Draft) {\n\
            this.client.emit(TOPIC, draft);\n\
          }\n\
        }\n\
        const PATTERN = { cmd: 'note' };";
    let asyncapi = AsyncApi {
        publishers: [publisher("publish")]
            .into_iter()
            .chain(AsyncApi::default().publishers)
            .collect(),
        ..AsyncApi::default()
    };
    let (events, _) = extract(
        "optional",
        &[("listener.ts", controller), ("books.service.ts", service)],
        asyncapi,
    );
    let ops: Vec<(&str, &Value)> = events
        .iter()
        .map(|e| (e.channel.as_str(), &e.payload))
        .collect();
    assert_eq!(
        ops,
        [
            (
                r#"{"cmd":"note"}"#,
                &json!({
                    "type": "object",
                    "properties": { "id": { "type": "string" }, "note": { "type": "string" } },
                    "required": ["id"]
                })
            ),
            (
                "optional",
                &json!({
                    "type": "object",
                    "properties": {
                        "subtitle": { "type": "string" },
                        "title": { "type": "string" },
                        "maybe": { "type": "string" },
                        "note": { "type": "string" },
                        "label": { "type": "string" },
                        "tag": { "type": "string" }
                    },
                    "required": ["title"]
                })
            ),
            (
                "fallback",
                &json!({
                    "type": "object",
                    "properties": {
                        "subtitle": { "type": "string" },
                        "count": { "anyOf": [{ "type": "number" }, { "type": "string" }] },
                        "title": { "type": "string" }
                    },
                    "required": ["subtitle", "count", "title"]
                })
            ),
            ("reassigned", &json!({ "x-unresolved": "later" })),
            (
                "spread",
                &json!({ "x-unresolved": "{ data: draft, ...{ data: 2 } }" })
            ),
            (r#"{"cmd":"note"}"#, &json!({ "type": "number" })),
        ]
    );
    assert_eq!(
        crate::diag::take_warnings(),
        ["BooksService.shadowed: cannot evaluate the channel of a `emit` call; it is left out"]
    );
}

#[test]
fn unknown_keys_dictionaries_and_shadowing_names_are_not_guessed() {
    crate::diag::take_warnings();
    let controller = "const KEY = 'cmd';\n\
        @Controller()\n\
        export class Listener {\n\
          @MessagePattern({ [KEY]: 'sum' }) sum(@Payload() n: number) {}\n\
          @MessagePattern({ [dynamicKey()]: 'sum' }) other(@Payload() n: number) {}\n\
        }";
    let service = "import { BookDto } from './events';\n\
        const TOPIC = 'books';\n\
        export function toBook(): BookDto { return null as any; }\n\
        export class BooksService {\n\
          static client: EventEmitter;\n\
          client: ClientProxy;\n\
          constructor(private events: EventsClient) {}\n\
          send(key: string, labels: Record<string, string>, maybe: string | undefined, { TOPIC: renamed }: { TOPIC: string }) {\n\
            this.client.emit('computed', { id: 'a', [key]: 1 });\n\
            this.events.publish('computed_data', { data: 1, [key]: 2 });\n\
            this.client.emit('dictionary', { id: 1, ...labels });\n\
            this.client.emit('array', [maybe]);\n\
            function toBook(): number { return 1; }\n\
            this.client.emit('local_function', toBook());\n\
            const { TOPIC } = { TOPIC: 'other' };\n\
            this.client.emit(TOPIC, 1);\n\
          }\n\
        }";
    let asyncapi = AsyncApi {
        publishers: [publisher("publish")]
            .into_iter()
            .chain(AsyncApi::default().publishers)
            .collect(),
        ..AsyncApi::default()
    };
    let (events, _) = extract(
        "unknown",
        &[
            ("events.ts", EVENTS),
            ("listener.ts", controller),
            ("books.service.ts", service),
        ],
        asyncapi,
    );
    let ops: Vec<(&str, &Value)> = events
        .iter()
        .map(|e| (e.channel.as_str(), &e.payload))
        .collect();
    assert_eq!(
        ops,
        [
            (r#"{"cmd":"sum"}"#, &json!({ "type": "number" })),
            (
                "computed",
                &json!({ "x-unresolved": "{ id: 'a', [key]: 1 }" })
            ),
            (
                "computed_data",
                &json!({ "x-unresolved": "{ data: 1, [key]: 2 }" })
            ),
            (
                "dictionary",
                &json!({ "x-unresolved": "{ id: 1, ...labels }" })
            ),
            (
                "array",
                &json!({
                    "type": "array",
                    "items": { "anyOf": [{ "type": "null" }, { "type": "string" }] }
                })
            ),
            ("local_function", &json!({ "x-unresolved": "toBook()" })),
        ]
    );
    assert_eq!(
        crate::diag::take_warnings(),
        [
            "Listener.other: cannot evaluate its MessagePattern pattern; it is left out",
            "BooksService.send: cannot evaluate the channel of a `emit` call; it is left out",
        ]
    );
}

#[test]
fn optional_operands_and_calls_may_be_undefined() {
    crate::diag::take_warnings();
    let service = "import { BookDto, Envelope } from './events';\n\
        const KEY = 'id';\n\
        export function note(): string | undefined { return undefined; }\n\
        export class BooksService {\n\
          constructor(private client?: ClientProxy, private other: ClientProxy = make()) {}\n\
          async envelope(): Promise<Envelope<BookDto>> { return null as any; }\n\
          async send(book: BookDto | undefined, KEY: string) {\n\
            this.client.emit('lone', { ...book });\n\
            this.other.emit('mixed', { ...book, extra: 1 });\n\
            this.client.emit('call', { note: note(), list: [note()] });\n\
            this.client.emit('awaited', await this.envelope());\n\
            this.client.emit('shadowed_key', { id: 'a', [KEY]: 1 });\n\
            try {} catch (TOPIC) { this.client.emit(TOPIC as string, 1); }\n\
          }\n\
        }\n\
        const TOPIC = 'books';";
    let asyncapi = AsyncApi {
        payload_wrappers: vec!["Envelope".into()],
        ..AsyncApi::default()
    };
    let (events, _) = extract(
        "optional-operands",
        &[("events.ts", EVENTS), ("books.service.ts", service)],
        asyncapi,
    );
    let ops: Vec<(&str, &Value)> = events
        .iter()
        .map(|e| (e.channel.as_str(), &e.payload))
        .collect();
    assert_eq!(
        ops,
        [
            (
                "lone",
                &json!({ "anyOf": [
                    { "$ref": "#/components/schemas/BookDto" },
                    { "type": "object", "maxProperties": 0 }
                ] })
            ),
            (
                "mixed",
                &json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" },
                        "extra": { "type": "number" }
                    },
                    "required": ["extra"]
                })
            ),
            (
                "call",
                &json!({
                    "type": "object",
                    "properties": {
                        "note": { "type": "string" },
                        "list": {
                            "type": "array",
                            "items": { "anyOf": [{ "type": "null" }, { "type": "string" }] }
                        }
                    },
                    "required": ["list"]
                })
            ),
            (
                "awaited",
                &json!({ "$ref": "#/components/schemas/BookDto" })
            ),
            (
                "shadowed_key",
                &json!({ "x-unresolved": "{ id: 'a', [KEY]: 1 }" })
            ),
        ]
    );
    assert_eq!(
        crate::diag::take_warnings(),
        ["BooksService.send: cannot evaluate the channel of a `emit` call; it is left out"]
    );
}

#[test]
fn optional_calls_nested_classes_and_constructors() {
    let service = "import { BookDto } from './events';\n\
        export class Box<T = string> { constructor(public value: T) {} }\n\
        export class Draft { subtitle?: string; }\n\
        export class BooksService {\n\
          constructor(private client: ClientProxy) {}\n\
          async send(args: [BookDto], draft: Draft, p: Promise<string | undefined>) {\n\
            this.client?.emit('optional_receiver', 1);\n\
            this.client.emit?.('optional_call', 1);\n\
            this.client!.emit('non_null', 1);\n\
            this.client.emit('spread_args', ...args);\n\
            this.client.emit('typed_new', new Box<number>(1));\n\
            class BookDto { count = 1; }\n\
            this.client.emit('local_new', new BookDto());\n\
            this.client.emit('bracket', { subtitle: draft['subtitle'], note: await p });\n\
            this.client.emit('getter', { get id() { return 1; } });\n\
            class Inner { client: EventEmitter; run() { this.client.emit('inner', 1); } }\n\
          }\n\
        }";
    let (events, components) = extract(
        "optional-calls",
        &[("events.ts", EVENTS), ("books.service.ts", service)],
        AsyncApi::default(),
    );
    let ops: Vec<(&str, &Value)> = events
        .iter()
        .map(|e| (e.channel.as_str(), &e.payload))
        .collect();
    assert_eq!(
        ops,
        [
            ("optional_receiver", &json!({ "type": "number" })),
            ("optional_call", &json!({ "type": "number" })),
            ("non_null", &json!({ "type": "number" })),
            ("spread_args", &json!({ "x-unresolved": "...arguments" })),
            (
                "typed_new",
                &json!({ "$ref": "#/components/schemas/BoxNumber" })
            ),
            ("local_new", &json!({ "x-unresolved": "new BookDto()" })),
            (
                "bracket",
                &json!({
                    "type": "object",
                    "properties": {
                        "subtitle": { "type": "string" },
                        "note": { "type": "string" }
                    }
                })
            ),
            (
                "getter",
                &json!({ "x-unresolved": "{ get id() { return 1; } }" })
            ),
        ]
    );
    assert_eq!(
        components.schemas["BoxNumber"]["properties"]["value"],
        json!({ "type": "number" })
    );
}
