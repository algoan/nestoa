//! Tests of `@EventPattern`/`@MessagePattern` handlers and their payloads.

use super::*;

#[test]
fn handlers_receive_their_pattern_with_the_unwrapped_payload() {
    let controller = "import { EventName, Envelope, EventPayload, BookDto } from './events';\n\
        @Controller()\n\
        export class BookListenerController {\n\
          /** Index a book. */\n\
          @EventPattern(EventName.BOOK_PUBLISHED)\n\
          onPublished(@Payload() message: Envelope<EventPayload<BookDto>>) {}\n\
          @MessagePattern({ role: 'book', cmd: 'count' })\n\
          count(data: { shelf: string }, @Ctx() ctx: unknown) {}\n\
          @EventPattern('book_archived')\n\
          onArchived(@Payload('id') id: string, @Payload('reason') reason?: string, @Payload('by') by: string = 'staff') {}\n\
          notAHandler() {}\n\
        }\n\
        export class NotAController {\n\
          @EventPattern('ignored') on(@Payload() p: string) {}\n\
        }";
    let asyncapi = AsyncApi {
        payload_wrappers: vec!["Envelope".into(), "EventPayload".into()],
        ..AsyncApi::default()
    };
    let (events, _) = extract(
        "consumers",
        &[("events.ts", EVENTS), ("books.controller.ts", controller)],
        asyncapi,
    );
    let ops: Vec<(Action, &str, &str, &Value)> = events
        .iter()
        .map(|e| (e.action, e.channel.as_str(), e.handler.as_str(), &e.payload))
        .collect();
    assert_eq!(
        ops,
        [
            (
                Action::Receive,
                "book_published",
                "BookListenerController.onPublished",
                &json!({ "$ref": "#/components/schemas/BookDto" })
            ),
            (
                Action::Receive,
                r#"{"cmd":"count","role":"book"}"#,
                "BookListenerController.count",
                &json!({
                    "type": "object",
                    "properties": { "shelf": { "type": "string" } },
                    "required": ["shelf"]
                })
            ),
            (
                Action::Receive,
                "book_archived",
                "BookListenerController.onArchived",
                &json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "reason": { "type": "string" },
                        "by": { "type": "string" }
                    },
                    "required": ["id"]
                })
            ),
        ]
    );
    assert_eq!(events[0].summary.as_deref(), Some("Index a book."));
    assert_eq!(events[0].tag, "BookListener");
}

#[test]
fn an_unevaluable_pattern_warns_and_is_left_out() {
    crate::diag::take_warnings();
    let controller = "@Controller()\n\
        export class Listener {\n\
          @EventPattern(dynamicName()) on(@Payload() p: string) {}\n\
        }";
    let (events, _) = extract("bad-pattern", &[("a.ts", controller)], AsyncApi::default());
    assert!(events.is_empty());
    assert_eq!(
        crate::diag::take_warnings(),
        ["Listener.on: cannot evaluate its EventPattern pattern; it is left out"]
    );
}

#[test]
fn a_payload_key_read_twice_is_required_once() {
    let controller = "@Controller()\n\
        export class Listener {\n\
          @EventPattern('book') on(@Payload('id') a: string, @Payload('id') b: string) {}\n\
        }";
    let (events, _) = extract("twice", &[("a.ts", controller)], AsyncApi::default());
    assert_eq!(events[0].payload["required"], json!(["id"]));
}

#[test]
fn an_undefined_payload_key_is_no_null_property() {
    let controller = "type Missing = void;\n\
        @Controller()\n\
        export class Listener {\n\
          @EventPattern('book') on(@Payload('id') id: string, @Payload('gone') gone: Missing) {}\n\
        }";
    let (events, _) = extract(
        "undefined-key",
        &[("a.ts", controller)],
        AsyncApi::default(),
    );
    assert_eq!(events[0].payload["properties"]["gone"], json!({}));
    assert_eq!(events[0].payload["required"], json!(["id"]));
}
