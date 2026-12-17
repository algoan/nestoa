//! Tests of the payload types inferred from method calls on values.

use super::*;

const BSON: &str = "export declare class BSONValue { inspect(): string; }\n\
    export declare class ObjectId extends BSONValue {\n\
      toHexString(): string;\n\
      equals(other: ObjectId): boolean;\n\
      equals(other: string): boolean;\n\
      toJSON(): string;\n\
      toJSON(raw: true): Uint8Array;\n\
      static createFromTime(time: number): ObjectId;\n\
    }";

const PETS: &str = "import { ObjectId } from './bson';\n\
    export class Owner { id: ObjectId; nickname?(): string; }\n\
    export class Cat {\n\
      name: string;\n\
      ownerId: ObjectId;\n\
      owner(): Owner { return null as any; }\n\
      note(): string | undefined { return undefined; }\n\
      untyped() { return 1; }\n\
    }\n\
    export interface Named { label(): Promise<string>; }\n\
    export interface Clock extends Named { now(): Date; }\n\
    export interface Box<T> { get(): T; size(): number; self(): this; }";

#[test]
fn a_method_call_has_the_declared_return_type_of_its_receiver_type() {
    crate::diag::take_warnings();
    let service = "import { Box, Cat, Clock } from './pets';\n\
        export class ShelfService {\n\
          constructor(private client: ClientProxy, private clock: Clock) {}\n\
          async adopt(cat: Cat, box: Box<string>) {\n\
            const kitten = new Cat();\n\
            this.client.emit('own', cat.ownerId.toHexString());\n\
            this.client.emit('inherited', cat.ownerId.inspect());\n\
            this.client.emit('overloads', { same: cat.ownerId.equals('a'), differ: cat.ownerId.toJSON() });\n\
            this.client.emit('chained', cat.owner().id.toHexString());\n\
            this.client.emit('constructed', kitten.ownerId.toHexString());\n\
            this.client.emit('interface', { now: this.clock.now(), label: await this.clock.label() });\n\
            this.client.emit('optional', { note: cat.note(), name: cat.name });\n\
            this.client.emit('untyped', cat.untyped());\n\
            this.client.emit('generic', { value: box.get(), size: box.size(), self: box.self() });\n\
            this.client.emit('missing', cat.missing());\n\
          }\n\
        }";
    let (events, _) = extract(
        "method-calls",
        &[
            ("bson.d.ts", BSON),
            ("pets.ts", PETS),
            ("shelf.service.ts", service),
        ],
        AsyncApi::default(),
    );
    let ops: Vec<(&str, &Value)> = events
        .iter()
        .map(|e| (e.channel.as_str(), &e.payload))
        .collect();
    assert_eq!(
        ops,
        [
            ("own", &json!({ "type": "string" })),
            ("inherited", &json!({ "type": "string" })),
            (
                "overloads",
                &json!({
                    "type": "object",
                    "properties": {
                        "same": { "type": "boolean" },
                        "differ": { "x-unresolved": "cat.ownerId.toJSON()" }
                    },
                    "required": ["same", "differ"]
                })
            ),
            ("chained", &json!({ "type": "string" })),
            ("constructed", &json!({ "type": "string" })),
            (
                "interface",
                &json!({
                    "type": "object",
                    "properties": {
                        "now": { "type": "string", "format": "date-time" },
                        "label": { "type": "string" }
                    },
                    "required": ["now", "label"]
                })
            ),
            (
                "optional",
                &json!({
                    "type": "object",
                    "properties": {
                        "note": { "type": "string" },
                        "name": { "type": "string" }
                    },
                    "required": ["name"]
                })
            ),
            ("untyped", &json!({ "x-unresolved": "cat.untyped()" })),
            (
                "generic",
                &json!({
                    "type": "object",
                    "properties": {
                        "value": { "x-unresolved": "box.get()" },
                        "size": { "type": "number" },
                        "self": { "x-unresolved": "box.self()" }
                    },
                    "required": ["value", "size", "self"]
                })
            ),
            ("missing", &json!({ "x-unresolved": "cat.missing()" })),
        ]
    );
    assert!(crate::diag::take_warnings().is_empty());
}

#[test]
fn a_receiver_the_member_shadows_or_that_is_untyped_is_not_followed() {
    let service = "import { Cat } from './pets';\n\
        export class ShelfService {\n\
          constructor(private client: ClientProxy) {}\n\
          adopt(cat: Cat, raw) {\n\
            class Cat { ownerId = 1; }\n\
            this.client.emit('shadowed', new Cat().ownerId.toHexString());\n\
            this.client.emit('untyped', raw.ownerId.toHexString());\n\
            const typed: Cat = new Cat();\n\
            this.client.emit('typed_shadowed', typed.ownerId.toHexString());\n\
            this.client.emit('asserted_shadowed', (raw as Cat).ownerId.toHexString());\n\
            let later = cat;\n\
            this.client.emit('reassignable', later.ownerId.toHexString());\n\
          }\n\
        }";
    let (events, _) = extract(
        "method-calls-shadowed",
        &[
            ("bson.d.ts", BSON),
            ("pets.ts", PETS),
            ("shelf.service.ts", service),
        ],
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
                "shadowed",
                &json!({ "x-unresolved": "new Cat().ownerId.toHexString()" })
            ),
            (
                "untyped",
                &json!({ "x-unresolved": "raw.ownerId.toHexString()" })
            ),
            (
                "typed_shadowed",
                &json!({ "x-unresolved": "typed.ownerId.toHexString()" })
            ),
            (
                "asserted_shadowed",
                &json!({ "x-unresolved": "(raw as Cat).ownerId.toHexString()" })
            ),
            (
                "reassignable",
                &json!({ "x-unresolved": "later.ownerId.toHexString()" })
            ),
        ]
    );
}
