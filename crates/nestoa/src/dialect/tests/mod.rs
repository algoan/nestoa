//! Tests of the 3.1 to 3.0.3 downgrade.

pub(crate) mod properties;

#[test]
fn draft_07_spells_tuples_with_an_items_array() {
    let mut schema = json!({
        "properties": {
            "closed": { "type": "array", "prefixItems": [{ "type": "string" }], "items": false },
            "open": { "type": "array", "prefixItems": [{ "type": "string" }], "items": { "type": "number" } },
            "bare": { "prefixItems": [{ "type": "string" }] },
            "list": { "type": "array", "items": { "type": "string" } }
        },
        "example": { "prefixItems": [] }
    });
    to_draft07(&mut schema);
    assert_eq!(
        schema,
        json!({
            "properties": {
                "closed": { "type": "array", "items": [{ "type": "string" }], "additionalItems": false },
                "open": { "type": "array", "items": [{ "type": "string" }], "additionalItems": { "type": "number" } },
                "bare": { "items": [{ "type": "string" }] },
                "list": { "type": "array", "items": { "type": "string" } }
            },
            "example": { "prefixItems": [] }
        })
    );
}

use super::*;

fn down(mut v: Value) -> Value {
    downgrade_to_30(&mut v);
    v
}

#[test]
fn widens_nullable_type_into_nullable_keyword() {
    assert_eq!(
        down(json!({"type": ["string", "null"], "description": "d"})),
        json!({"type": "string", "description": "d", "nullable": true})
    );
}

#[test]
fn rewrites_nullable_types_nested_in_properties_and_items() {
    assert_eq!(
        down(json!({
            "type": "object",
            "properties": {
                "a": {"type": ["number", "null"]},
                "b": {"type": "array", "items": {"type": ["string", "null"]}}
            }
        })),
        json!({
            "type": "object",
            "properties": {
                "a": {"type": "number", "nullable": true},
                "b": {"type": "array", "items": {"type": "string", "nullable": true}}
            }
        })
    );
}

#[test]
fn moves_enum_null_onto_the_nullable_keyword() {
    assert_eq!(
        down(json!({"type": ["string", "null"], "enum": ["a", "b", null]})),
        json!({"type": "string", "enum": ["a", "b"], "nullable": true})
    );
}

#[test]
fn leaves_nullable_off_a_typeless_enum() {
    assert_eq!(down(json!({"enum": ["a", null]})), json!({"enum": ["a"]}));
}

#[test]
fn unwraps_a_union_that_only_wrapped_a_null_branch() {
    assert_eq!(
        down(json!({"anyOf": [{"$ref": "#/components/schemas/A"}, {"type": "null"}]})),
        json!({"$ref": "#/components/schemas/A"})
    );
    assert_eq!(
        down(json!({"anyOf": [{"x-unresolved": "Foo"}, {"type": "null"}]})),
        json!({"x-unresolved": "Foo"})
    );
}

#[test]
fn keeps_a_real_union_and_only_drops_its_null_branch() {
    assert_eq!(
        down(json!({
            "anyOf": [{"$ref": "#/c/A"}, {"$ref": "#/c/B"}, {"type": "null"}],
            "description": "d"
        })),
        json!({"anyOf": [{"$ref": "#/c/A"}, {"$ref": "#/c/B"}], "description": "d"})
    );
}

#[test]
fn keeps_a_sole_member_wrapped_when_the_union_has_siblings() {
    assert_eq!(
        down(json!({"anyOf": [{"$ref": "#/c/A"}, {"type": "null"}], "description": "d"})),
        json!({"anyOf": [{"$ref": "#/c/A"}], "description": "d"})
    );
}

#[test]
fn merges_a_tuple_into_a_homogeneous_array_keeping_its_arity() {
    assert_eq!(
        down(json!({
            "type": "array",
            "prefixItems": [{"type": "number"}, {"type": "number"}],
            "items": false
        })),
        json!({"type": "array", "items": {"type": "number"}, "maxItems": 2})
    );
}

#[test]
fn merges_a_mixed_tuple_into_a_union_of_its_element_types() {
    assert_eq!(
        down(json!({
            "type": "array",
            "prefixItems": [{"type": "string"}, {"type": "number"}],
            "items": false
        })),
        json!({
            "type": "array",
            "items": {"anyOf": [{"type": "string"}, {"type": "number"}]},
            "maxItems": 2
        })
    );
}

#[test]
fn downgrades_a_tuple_of_nullable_elements() {
    assert_eq!(
        down(json!({
            "type": "array",
            "prefixItems": [{"type": ["string", "null"]}, {"type": ["string", "null"]}],
            "items": false
        })),
        json!({
            "type": "array",
            "items": {"type": "string", "nullable": true},
            "maxItems": 2
        })
    );
}

#[test]
fn empty_tuple_becomes_a_zero_length_array() {
    assert_eq!(
        down(json!({"type": "array", "prefixItems": [], "items": false})),
        json!({"type": "array", "items": {}, "maxItems": 0})
    );
}

#[test]
fn rewrites_the_lone_branch_a_union_unwrap_folds_up() {
    assert_eq!(
        down(json!({"oneOf": [{"type": ["string", "null"]}, {"type": "null"}]})),
        json!({"type": "string", "nullable": true})
    );
    assert_eq!(
        down(json!({
            "oneOf": [
                {"type": "array", "prefixItems": [{"type": "number"}], "items": false},
                {"type": "null"}
            ]
        })),
        json!({"type": "array", "items": {"type": "number"}, "maxItems": 1})
    );
}

#[test]
fn degrades_a_standalone_null_type_to_an_unconstrained_schema() {
    assert_eq!(
        down(json!({"type": "null", "description": "always null"})),
        json!({"description": "always null"})
    );
}

#[test]
fn handles_a_null_branch_in_both_union_keywords() {
    assert_eq!(
        down(json!({
            "oneOf": [{"type": "string"}, {"type": "null"}],
            "anyOf": [{"type": "integer"}, {"type": "null"}]
        })),
        json!({"oneOf": [{"type": "string"}], "anyOf": [{"type": "integer"}]})
    );
}

#[test]
fn never_rewrites_instance_data() {
    // `example`/`default`/`enum` values are documented payloads, not
    // schemas; a payload that happens to look like one must survive.
    let doc = json!({
        "type": "object",
        "example": {"type": "null", "range": {"prefixItems": [{"type": "number"}]}},
        "default": {"type": ["string", "null"]},
        "enum": [{"type": "null"}],
        "x-vendor": {"type": ["string", "null"]}
    });
    assert_eq!(down(doc.clone()), doc);
}

#[test]
fn downgrades_a_property_whose_name_is_a_skipped_keyword() {
    // `properties` keys are field names, not keywords: a DTO with a field
    // called `example` or `default` still needs its schema downgraded.
    assert_eq!(
        down(json!({
            "type": "object",
            "properties": {
                "example": {"type": ["string", "null"]},
                "default": {"type": ["number", "null"]},
                "x-status": {"type": ["boolean", "null"]}
            }
        })),
        json!({
            "type": "object",
            "properties": {
                "example": {"type": "string", "nullable": true},
                "default": {"type": "number", "nullable": true},
                "x-status": {"type": "boolean", "nullable": true}
            }
        })
    );
}

#[test]
fn splits_a_multi_type_array_into_a_union() {
    // `anyOf`, not `oneOf`: overlapping members such as integer/number
    // match more than one branch, which `oneOf` rejects.
    assert_eq!(
        down(json!({"type": ["integer", "number"]})),
        json!({"anyOf": [{"type": "integer"}, {"type": "number"}]})
    );
    // Nullability survives here — a branch with a plain `type` can carry
    // the flag, so it does not have to be dropped.
    assert_eq!(
        down(json!({"type": ["string", "number", "null"]})),
        json!({"anyOf": [{"type": "string", "nullable": true}, {"type": "number"}]})
    );
}

#[test]
fn converts_const_to_a_single_value_enum() {
    assert_eq!(
        down(json!({"type": "string", "const": "ok"})),
        json!({"type": "string", "enum": ["ok"]})
    );
    // A const of null is a null-only schema by another name.
    assert_eq!(down(json!({"const": null})), json!({}));
    // The instance value itself is never walked.
    assert_eq!(
        down(json!({"const": {"type": "null"}})),
        json!({"enum": [{"type": "null"}]})
    );
}

#[test]
fn merges_an_open_tuple_with_its_tail_and_leaves_it_uncapped() {
    assert_eq!(
        down(json!({
            "type": "array",
            "prefixItems": [{"type": "string"}],
            "items": {"type": "number"}
        })),
        json!({
            "type": "array",
            "items": {"anyOf": [{"type": "string"}, {"type": "number"}]}
        })
    );
    // A tail that admits anything leaves every element unconstrained.
    for tail in [json!(true), Value::Null] {
        let mut doc = json!({"type": "array", "prefixItems": [{"type": "string"}]});
        if !tail.is_null() {
            doc["items"] = tail;
        }
        assert_eq!(down(doc), json!({"type": "array", "items": {}}));
    }
}

#[test]
fn rewrites_numeric_exclusive_bounds_as_boolean_flags() {
    assert_eq!(
        down(json!({"type": "number", "exclusiveMinimum": 0, "exclusiveMaximum": 10})),
        json!({
            "type": "number",
            "minimum": 0,
            "exclusiveMinimum": true,
            "maximum": 10,
            "exclusiveMaximum": true
        })
    );
    // An inclusive bound that is already tighter wins.
    assert_eq!(
        down(json!({"type": "number", "minimum": 5, "exclusiveMinimum": 0})),
        json!({"type": "number", "minimum": 5})
    );
    // Already 3.0.
    let flagged = json!({"type": "number", "minimum": 0, "exclusiveMinimum": true});
    assert_eq!(down(flagged.clone()), flagged);
}

#[test]
fn keeps_the_first_of_a_schema_examples_array_as_its_example() {
    assert_eq!(
        down(json!({"type": "string", "examples": ["a", "b"]})),
        json!({"type": "string", "example": "a"})
    );
    assert_eq!(
        down(json!({"type": "string", "example": "x", "examples": ["a"]})),
        json!({"type": "string", "example": "x"})
    );
    // A media type's `examples` map is valid 3.0.3.
    let media = json!({"examples": {"one": {"value": 1}}});
    assert_eq!(down(media.clone()), media);
}

#[test]
fn a_null_only_enum_becomes_unconstrained() {
    assert_eq!(
        down(json!({"enum": [null], "description": "d"})),
        json!({"description": "d"})
    );
}

#[test]
fn keeps_explicit_bounds_and_intersects_the_cap() {
    // An existing `minItems` is the source's own constraint and survives;
    // `maxItems` is intersected with the closed length, never widened.
    assert_eq!(
        down(json!({
            "type": "array",
            "prefixItems": [{"type": "number"}, {"type": "number"}],
            "items": false,
            "minItems": 1,
            "maxItems": 5
        })),
        json!({
            "type": "array",
            "items": {"type": "number"},
            "minItems": 1,
            "maxItems": 2
        })
    );
    assert_eq!(
        down(json!({
            "type": "array",
            "prefixItems": [{"type": "number"}, {"type": "number"}],
            "items": false,
            "maxItems": 1
        }))["maxItems"],
        json!(1)
    );
}

#[test]
fn an_unconstrained_position_leaves_the_elements_unconstrained() {
    // `true` at one position admits anything there, so no single `items`
    // schema can narrow the others without rejecting it.
    assert_eq!(
        down(json!({
            "type": "array",
            "prefixItems": [{"type": "string"}, true],
            "items": false
        })),
        json!({"type": "array", "items": {}, "maxItems": 2})
    );
}

#[test]
fn intersects_const_with_an_existing_enum() {
    assert_eq!(
        down(json!({"type": "string", "const": "A", "enum": ["A", "B"]})),
        json!({"type": "string", "enum": ["A"]})
    );
}

#[test]
fn a_null_only_type_array_becomes_unconstrained() {
    assert_eq!(
        down(json!({"type": ["null"], "description": "d"})),
        json!({"description": "d"})
    );
}

#[test]
fn is_idempotent_on_an_already_downgraded_document() {
    let once = down(json!({
        "type": "object",
        "properties": {
            "a": {"type": ["string", "null"]},
            "b": {"anyOf": [{"$ref": "#/c/A"}, {"type": "null"}]},
            "c": {"type": "array", "prefixItems": [{"type": "number"}], "items": false}
        }
    }));
    assert_eq!(down(once.clone()), once);
}

#[test]
fn leaves_a_3_0_document_untouched() {
    let doc = json!({
        "openapi": "3.0.3",
        "paths": {"/a": {"get": {"responses": {"200": {"description": "OK"}}}}},
        "components": {"schemas": {"A": {"type": "string", "nullable": true}}}
    });
    assert_eq!(down(doc.clone()), doc);
}

#[test]
fn compares_large_integer_bounds_exactly() {
    assert_eq!(
        down(json!({
            "type": "integer",
            "minimum": 18014398509481986_i64,
            "exclusiveMinimum": 18014398509481984_i64
        })),
        json!({"type": "integer", "minimum": 18014398509481986_i64})
    );
    assert_eq!(
        down(json!({
            "type": "integer",
            "maximum": 18014398509481984_i64,
            "exclusiveMaximum": 18014398509481986_i64
        })),
        json!({"type": "integer", "maximum": 18014398509481984_i64})
    );
}

#[test]
fn compares_mixed_integer_and_float_bounds_exactly() {
    let doc = json!({
        "type": "integer",
        "minimum": 18014398509481986_i64,
        "exclusiveMinimum": 18014398509481984.0
    });
    assert_eq!(
        down(doc),
        json!({"type": "integer", "minimum": 18014398509481986_i64})
    );
}
