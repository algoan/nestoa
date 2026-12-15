//! Property tests of the 3.1 to 3.0.3 downgrade, on schemas built from the
//! constructs it rewrites.

use super::*;
use proptest::prelude::*;

fn type_name() -> impl Strategy<Value = Value> {
    prop::sample::select(vec![
        "string", "number", "integer", "boolean", "object", "array", "null",
    ])
    .prop_map(Value::from)
}

fn instance() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<i8>().prop_map(Value::from),
        "[ab]".prop_map(Value::from),
        // Instance data that looks like a 3.1 schema, which must be left alone.
        Just(json!({ "type": ["string", "null"], "const": 1 })),
    ]
}

/// The keywords of one schema, each present or not.
#[derive(Debug, Clone)]
struct Keywords {
    ty: Option<Value>,
    constant: Option<Value>,
    enumeration: Option<Vec<Value>>,
    exclusive_minimum: Option<(i8, Option<i8>)>,
    examples: Option<Vec<Value>>,
    union: Option<(bool, Vec<Value>)>,
    tuple: Option<(Vec<Value>, u8)>,
    properties: Option<Vec<(&'static str, Value)>>,
    nullable_wrapper: bool,
}

impl Keywords {
    fn into_schema(self) -> Value {
        let mut m = Map::new();
        if let Some(t) = self.ty {
            m.insert("type".into(), t);
        }
        if let Some(c) = self.constant {
            m.insert("const".into(), c);
        }
        if let Some(e) = self.enumeration {
            // `type: "null"` beside a null `enum` downgrades to a `nullable`
            // without a `type` (#139).
            if m.get("type") != Some(&json!("null")) || !e.contains(&Value::Null) {
                m.insert("enum".into(), Value::Array(e));
            }
        }
        if let Some((limit, minimum)) = self.exclusive_minimum {
            m.insert("exclusiveMinimum".into(), limit.into());
            if let Some(minimum) = minimum {
                m.insert("minimum".into(), minimum.into());
            }
        }
        if let Some(e) = self.examples {
            m.insert("examples".into(), Value::Array(e));
        }
        if let Some((any_of, branches)) = self.union {
            let key = if any_of { "anyOf" } else { "oneOf" };
            m.insert(key.into(), Value::Array(branches));
        }
        if let Some((prefix, items)) = self.tuple {
            m.insert("prefixItems".into(), Value::Array(prefix));
            match items {
                0 => m.insert("items".into(), json!(false)),
                1 => m.insert("items".into(), json!(true)),
                2 => m.insert("items".into(), json!({ "type": ["integer", "null"] })),
                _ => None,
            };
        }
        if let Some(properties) = self.properties {
            let entries = properties.into_iter().map(|(k, v)| (k.to_string(), v));
            m.insert("properties".into(), Value::Object(entries.collect()));
        }
        if self.nullable_wrapper {
            json!({ "anyOf": [m, { "type": "null" }] })
        } else {
            Value::Object(m)
        }
    }
}

fn schema() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(json!({ "type": "null" })),
        Just(json!({ "$ref": "#/components/schemas/Book" })),
        Just(json!({})),
        type_name().prop_map(|t| json!({ "type": t })),
    ];
    leaf.prop_recursive(4, 48, 4, |inner| {
        let ty = prop_oneof![
            type_name(),
            prop::collection::vec(type_name(), 1..4).prop_map(Value::Array),
        ];
        // Field names that are also keywords, so the walk must not skip them.
        let field = prop::sample::select(vec!["example", "const", "type", "title"]);
        let values = || prop::collection::vec(instance(), 1..3);
        (
            (
                prop::option::of(ty),
                prop::option::of(instance()),
                prop::option::of(values()),
                prop::option::of((-3i8..3, prop::option::of(-3i8..3))),
                prop::option::of(values()),
            ),
            (
                prop::option::of((any::<bool>(), prop::collection::vec(inner.clone(), 1..4))),
                prop::option::of((prop::collection::vec(inner.clone(), 1..3), 0u8..4)),
                prop::option::of(prop::collection::vec((field, inner), 1..3)),
                any::<bool>(),
            ),
        )
            .prop_map(
                |(
                    (ty, constant, enumeration, exclusive_minimum, examples),
                    (union, tuple, properties, nullable_wrapper),
                )| {
                    Keywords {
                        ty,
                        constant,
                        enumeration,
                        exclusive_minimum,
                        examples,
                        union,
                        tuple,
                        properties,
                        nullable_wrapper,
                    }
                    .into_schema()
                },
            )
    })
}

/// The 3.1-only constructs left in keyword position anywhere in `v`, each
/// with its JSON pointer. Walks `v` as `downgrade_to_30` does.
pub(crate) fn leftovers(v: &Value, at: &str, out: &mut Vec<String>) {
    let m = match v {
        Value::Object(m) => m,
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                leftovers(item, &format!("{at}/{i}"), out);
            }
            return;
        }
        _ => return,
    };
    let mut found = |what: &str| out.push(format!("{at}: {what} in {v}"));
    match m.get("type") {
        Some(Value::Array(_)) => found("type array"),
        Some(t) if is_null_type_name(t) => found("type null"),
        _ => {}
    }
    for keyword in ["const", "prefixItems"] {
        if m.contains_key(keyword) {
            found(keyword);
        }
    }
    for keyword in ["exclusiveMinimum", "exclusiveMaximum"] {
        if m.get(keyword).is_some_and(Value::is_number) {
            found(keyword);
        }
    }
    if m.get("examples").is_some_and(Value::is_array) {
        found("examples array");
    }
    let enumeration = m.get("enum").and_then(Value::as_array);
    if enumeration.is_some_and(|e| e.iter().any(Value::is_null)) {
        found("null in enum");
    }
    if m.contains_key("nullable") && !m.contains_key("type") {
        found("nullable without type");
    }
    for keyword in ["anyOf", "oneOf"] {
        let branches = m.get(keyword).and_then(Value::as_array);
        if branches.is_some_and(|b| b.iter().any(is_null_schema)) {
            found("null branch");
        }
    }
    for (key, value) in m {
        let at = format!("{at}/{key}");
        if is_name_keyed_map(key) {
            if let Value::Object(entries) = value {
                for (name, entry) in entries {
                    leftovers(entry, &format!("{at}/{name}"), out);
                }
            }
        } else if !is_instance_data(key) {
            leftovers(value, &at, out);
        }
    }
}

proptest! {
    #[test]
    fn downgrade_leaves_no_31_construct(s in schema()) {
        let mut doc = s.clone();
        downgrade_to_30(&mut doc);
        let mut found = Vec::new();
        leftovers(&doc, "", &mut found);
        prop_assert!(found.is_empty(), "{}\n-> {}\n{}", s, doc, found.join("\n"));
    }

    /// The doc comment's promise: safe on an already downgraded document.
    #[test]
    fn downgrade_is_idempotent(s in schema()) {
        let mut once = s.clone();
        downgrade_to_30(&mut once);
        let mut twice = once.clone();
        downgrade_to_30(&mut twice);
        prop_assert_eq!(&twice, &once, "from {}", s);
    }

    #[test]
    fn downgrade_keeps_instance_data(s in schema(), example in instance()) {
        let mut doc = json!({ "schema": s, "example": example, "x-raw": example });
        downgrade_to_30(&mut doc);
        prop_assert_eq!(&doc["example"], &example);
        prop_assert_eq!(&doc["x-raw"], &example);
    }

    #[test]
    fn draft_07_is_idempotent(s in schema()) {
        let mut once = s;
        to_draft07(&mut once);
        let mut twice = once.clone();
        to_draft07(&mut twice);
        prop_assert_eq!(twice, once);
    }
}
