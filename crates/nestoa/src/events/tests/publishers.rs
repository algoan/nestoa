//! Tests of publish calls: which calls publish, from which members, and payload wrappers.

use super::*;

#[test]
fn publish_calls_send_with_the_type_argument_or_the_inferred_payload() {
    crate::diag::take_warnings();
    let service = "import { EventName, BookDto } from './events';\n\
        import { toBook } from './mappers';\n\
        export class EventsClient { publish(topic: string, options: object): void {} }\n\
        export class BooksService {\n\
          constructor(private readonly events: EventsClient, private readonly other: Other) {}\n\
          private label: string;\n\
          create(book: BookDto, count: number) {\n\
            this.events.publish<BookDto>(EventName.BOOK_PUBLISHED, { data: build() });\n\
            const summary = { id: book.id, count, label: this.label, kind: EventName.BOOK_PUBLISHED };\n\
            this.events.publish('book_summary', { data: summary });\n\
            this.events.publish('book_mapped', { data: toBook(book) });\n\
            this.events.publish('book_own', { data: this.own() });\n\
            this.events.publish('book_cast', { data: unknownCall() as BookDto });\n\
            this.events.publish('book_list', { data: [book, book] });\n\
            this.events.publish('book_empty', { data: undefined });\n\
            this.events.publish('book_untyped', { data: unknownCall(book) });\n\
            this.events.publish(dynamicName(), { data: book });\n\
            this.other.publish('not_a_publisher', { data: book });\n\
          }\n\
          own(): Promise<BookDto> { return null as any; }\n\
        }";
    let mappers = "import { BookDto } from './events';\n\
        export function toBook(b: unknown): BookDto;\n\
        export function toBook(b: unknown): BookDto { return b as BookDto; }";
    let asyncapi = AsyncApi {
        publishers: vec![Publisher {
            receiver_types: vec!["EventsClient".into()],
            ..publisher("publish")
        }],
        ..AsyncApi::default()
    };
    let (events, _) = extract(
        "publishers",
        &[
            ("events.ts", EVENTS),
            ("mappers.ts", mappers),
            ("books.service.ts", service),
        ],
        asyncapi,
    );
    let book = json!({ "$ref": "#/components/schemas/BookDto" });
    let ops: Vec<(&str, &Value)> = events
        .iter()
        .inspect(|e| {
            assert_eq!(e.action, Action::Send);
            assert_eq!(e.handler, "BooksService.create");
        })
        .map(|e| (e.channel.as_str(), &e.payload))
        .collect();
    assert_eq!(
        ops,
        [
            ("book_published", &book),
            (
                "book_summary",
                &json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "count": { "type": "number" },
                        "label": { "type": "string" },
                        "kind": { "$ref": "#/components/schemas/EventName" }
                    },
                    "required": ["id", "count", "label", "kind"]
                })
            ),
            ("book_mapped", &book),
            ("book_own", &book),
            ("book_cast", &book),
            ("book_list", &json!({ "type": "array", "items": book })),
            ("book_empty", &Value::Null),
            (
                "book_untyped",
                &json!({ "x-unresolved": "unknownCall(book)" })
            ),
        ]
    );
    assert_eq!(
        crate::diag::take_warnings(),
        ["BooksService.create: cannot evaluate the channel of a `publish` call; it is left out"]
    );
}

#[test]
fn nest_client_proxy_calls_are_publishers_by_default() {
    let service = "import { BookDto } from './events';\n\
        export class BooksService {\n\
          constructor(@Inject('BROKER') private readonly client: ClientProxy, private bus: EventEmitter) {}\n\
          create(book: BookDto) {\n\
            this.client.emit<void, BookDto>('book_created', book);\n\
            this.client.send('book_count', { shelf: 'a' });\n\
            this.client.send({ cmd: 'sum' }, [1, 2]);\n\
            this.bus.emit('in_process', book);\n\
          }\n\
        }";
    let (events, _) = extract(
        "client-proxy",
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
            (
                "book_created",
                &json!({ "$ref": "#/components/schemas/BookDto" })
            ),
            (
                "book_count",
                &json!({
                    "type": "object",
                    "properties": { "shelf": { "type": "string" } },
                    "required": ["shelf"]
                })
            ),
            (
                r#"{"cmd":"sum"}"#,
                &json!({ "type": "array", "items": { "type": "number" } })
            ),
        ]
    );
}

#[test]
fn wrappers_are_only_unwrapped_at_the_payload_root() {
    let service = "import { Envelope, BookDto } from './events';\n\
        export class Base { constructor(protected client: ClientProxy) {} }\n\
        export class BooksService extends Base {\n\
          send(envelope: Envelope<BookDto>) {\n\
            this.client.emit('whole', envelope);\n\
            this.client.emit('nested', { nested: envelope });\n\
          }\n\
        }";
    let asyncapi = AsyncApi {
        payload_wrappers: vec!["Envelope".into()],
        ..AsyncApi::default()
    };
    let (events, _) = extract(
        "root-wrappers",
        &[("events.ts", EVENTS), ("books.service.ts", service)],
        asyncapi,
    );
    let payloads: Vec<(&str, &Value)> = events
        .iter()
        .map(|e| (e.channel.as_str(), &e.payload))
        .collect();
    assert_eq!(
        payloads,
        [
            ("whole", &json!({ "$ref": "#/components/schemas/BookDto" })),
            (
                "nested",
                &json!({
                    "type": "object",
                    "properties": { "nested": { "$ref": "#/components/schemas/EnvelopeBookDto" } },
                    "required": ["nested"]
                })
            ),
        ]
    );
}

#[test]
fn every_member_kind_publishes_and_inherited_fields_type_the_receiver() {
    let base = "export class Base { constructor(protected readonly client: ClientProxy) {} }";
    let service = "import { Base } from './base';\n\
        import { BookDto } from './events';\n\
        export class BooksService extends Base {\n\
          #publish = (book: BookDto) => this.client.emit('private_prop', book);\n\
          static { this.client.emit('static_block', 1); }\n\
        }\n\
        export class Seeder {\n\
          constructor(private book: BookDto, private client: ClientProxy) {\n\
            this.client.emit('constructor', book);\n\
          }\n\
        }";
    let (events, _) = extract(
        "members",
        &[
            ("events.ts", EVENTS),
            ("base.ts", base),
            ("books.service.ts", service),
        ],
        AsyncApi::default(),
    );
    let book = json!({ "$ref": "#/components/schemas/BookDto" });
    let ops: Vec<(&str, &str, &Value)> = events
        .iter()
        .map(|e| (e.handler.as_str(), e.channel.as_str(), &e.payload))
        .collect();
    assert_eq!(
        ops,
        [
            ("BooksService.#publish", "private_prop", &book),
            (
                "BooksService.static",
                "static_block",
                &json!({ "type": "number" })
            ),
            ("Seeder.constructor", "constructor", &book),
        ]
    );
}
