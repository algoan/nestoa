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
    let service = "import { Box, Cat } from './pets';\n\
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
          generic<Cat extends { ownerId: { toHexString(): number } }>(cat: Cat) {\n\
            this.client.emit('type_parameter', cat.ownerId.toHexString());\n\
          }\n\
          local(raw: unknown) {\n\
            interface Cat { ownerId: { toHexString(): number } }\n\
            this.client.emit('local_interface', (raw as Cat).ownerId.toHexString());\n\
          }\n\
        }\n\
        export class GenericShelf<Cat> {\n\
          constructor(private client: ClientProxy, private pet: Cat) {}\n\
          send() { this.client.emit('class_parameter', this.pet.ownerId.toHexString()); }\n\
        }\n\
        export class Holder<Cat> { held: Cat; }\n\
        export class HeldShelf extends Holder<{ ownerId: { toHexString(): number } }> {\n\
          constructor(private client: ClientProxy, private kitten: Cat) { super(); }\n\
          send() { this.client.emit('inherited_parameter', this.held.ownerId.toHexString()); }\n\
          rename<Cat>() { this.client.emit('field_named_like_a_parameter', this.kitten.ownerId.toHexString()); }\n\
          sized<T>(box: Box<T>) { this.client.emit('type_argument', box.size()); }\n\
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
            (
                "type_parameter",
                &json!({ "x-unresolved": "cat.ownerId.toHexString()" })
            ),
            (
                "local_interface",
                &json!({ "x-unresolved": "(raw as Cat).ownerId.toHexString()" })
            ),
            (
                "class_parameter",
                &json!({ "x-unresolved": "this.pet.ownerId.toHexString()" })
            ),
            (
                "inherited_parameter",
                &json!({ "x-unresolved": "this.held.ownerId.toHexString()" })
            ),
            ("field_named_like_a_parameter", &json!({ "type": "string" })),
            ("type_argument", &json!({ "type": "number" })),
        ]
    );
}

#[test]
fn the_nearest_declaration_of_a_member_hides_the_inherited_ones() {
    let shapes = "export class Reading { level: number; }\n\
        export class Base { read(): Reading { return null as any; } value(): string | number { return 1; } }\n\
        export class Derived<Reading> extends Base { value = () => 1; }\n\
        export interface Measured { value(): string | number; }\n\
        export interface Gauge extends Measured { value: () => number; }\n\
        const label = 'count' as const;\n\
        export interface Named { label(): string; }\n\
        export interface Pet extends Named { [label](): number; }\n\
        export namespace A { export interface Entry { text(): string; } }\n\
        export namespace B { export interface Entry extends A.Entry {} }";
    let service = "import { B, Derived, Gauge, Pet } from './shapes';\n\
        export class ShelfService {\n\
          constructor(private client: ClientProxy) {}\n\
          adopt(derived: Derived<string>, gauge: Gauge, pet: Pet, entry: B.Entry, raw: unknown) {\n\
            this.client.emit('unrelated_parameter', derived.read());\n\
            this.client.emit('class_field', derived.value());\n\
            this.client.emit('interface_property', gauge.value());\n\
            this.client.emit('computed_key', pet.label());\n\
            this.client.emit('namespaces', entry.text());\n\
            this.client.emit('angle_bracket', (<Pet>raw).label());\n\
          }\n\
        }";
    let (events, _) = extract(
        "method-calls-nearest",
        &[("shapes.ts", shapes), ("shelf.service.ts", service)],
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
                "unrelated_parameter",
                &json!({ "$ref": "#/components/schemas/Reading" })
            ),
            ("class_field", &json!({ "x-unresolved": "derived.value()" })),
            ("interface_property", &json!({ "type": "number" })),
            ("computed_key", &json!({ "type": "string" })),
            ("namespaces", &json!({ "type": "string" })),
            ("angle_bracket", &json!({ "type": "string" })),
        ]
    );
}
