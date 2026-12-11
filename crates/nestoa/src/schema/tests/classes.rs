//! Tests of class lowering: heritage, members, decorators and initialisers.

use super::*;

#[test]
fn class_extends_emits_allof_with_base_ref() {
    let (project, dir) = project_from(&[
        ("base.ts", "export class Base { a?: string; }"),
        (
            "derived.ts",
            "import { Base } from './base';\nexport class Derived extends Base { b?: number; }",
        ),
    ]);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let derived_file = dir.join("derived.ts");
    let (decl_file, sym) = project
        .resolve(&derived_file, "Derived")
        .expect("resolve Derived");
    let schema = ctx.symbol_to_schema(&decl_file, &sym);
    let all_of = schema
        .get("allOf")
        .and_then(|v| v.as_array())
        .expect("allOf");
    assert_eq!(
        all_of[0].get("$ref").and_then(|v| v.as_str()),
        Some("#/components/schemas/Base")
    );
    let own = all_of.last().unwrap();
    assert!(own.get("properties").and_then(|p| p.get("b")).is_some());
    // The base class is collected into components for the $ref to point at.
    assert!(ctx.components.schemas.contains_key("Base"));
}

/// `static` members live on the constructor and are never part of an
/// instance's JSON, so they do not belong in a body schema — they are also
/// where internals like a logger live, whose types would otherwise be
/// pulled into `components.schemas`. A `private` *instance* field is a
/// different matter: TypeScript erases it, so it is still serialized and is
/// kept.
#[test]
fn static_class_props_are_omitted_but_private_instance_ones_are_kept() {
    let (project, dir) = project_from(&[(
        "dto.ts",
        r#"
            import { Logger } from '@nestjs/common';
            export class Account {
                private static readonly logger: Logger = new Logger('Account');
                static VERSION: number;
                private secret: string;
                public id: string;
                label?: string;
            }
            "#,
    )]);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let dto_file = dir.join("dto.ts");
    let (decl_file, sym) = project.resolve(&dto_file, "Account").unwrap();
    let schema = ctx.symbol_to_schema(&decl_file, &sym);

    let props = schema.get("properties").unwrap();
    assert!(props.get("id").is_some(), "public instance prop kept");
    assert!(props.get("label").is_some(), "optional public prop kept");
    assert!(
        props.get("secret").is_some(),
        "a private instance field is erased at runtime and still serialized",
    );
    assert!(props.get("logger").is_none(), "private static prop dropped");
    assert!(props.get("VERSION").is_none(), "static prop dropped");
    // The dropped members must not drag their types into the components.
    assert!(!components.schemas.contains_key("Logger"));
}

#[test]
fn constructor_parameter_properties_are_lowered() {
    let [pet] = lower_all(
        "",
        "export class Pet {\n\
           species = 'cat';\n\
           constructor(public name: string, private age?: number, readonly tag = 1, plain: boolean) {}\n\
         }",
        &["Pet"],
    )
    .try_into()
    .unwrap();
    assert_eq!(prop_names(&pet), ["species", "name", "age", "tag"]);
    assert_eq!(pet["properties"]["age"], json!({"type": "number"}));
    assert_eq!(pet["properties"]["tag"], json!({"type": "number"}));
    assert_eq!(required_names(&pet), ["species", "name", "tag"]);
}

#[test]
fn serialization_decorators_hide_or_relax_properties() {
    let [user] = lower_all(
        "",
        "export class User {\n\
           @Exclude() password: string;\n\
           @ApiHideProperty() internal: string;\n\
           @Exclude({ toClassOnly: true }) computed: string;\n\
           @ApiPropertyOptional() nickname: string;\n\
           @ApiProperty({ required: false, description: 'd' }) bio: string;\n\
           @ApiProperty({ required: true }) email: string;\n\
           @Transformer.Exclude() token: string;\n\
         }",
        &["User"],
    )
    .try_into()
    .unwrap();
    assert_eq!(prop_names(&user), ["computed", "nickname", "bio", "email"]);
    assert_eq!(required_names(&user), ["computed", "email"]);
}

#[test]
fn class_validator_decorators_constrain_properties() {
    let [shelter] = lower_all(
        "",
        "import {\n\
           IsInt, Min, Max, MinLength, MaxLength, Length, ArrayMinSize, ArrayMaxSize,\n\
           ArrayNotEmpty, IsEmail, IsUrl, IsUUID, IsDateString, Matches, IsPositive,\n\
           IsNegative,\n\
         } from 'class-validator';\n\
         const MAX_NAME = 100;\n\
         const LIMITS = { capacity: 1000 };\n\
         export class Shelter {\n\
           @MaxLength(MAX_NAME) name: string;\n\
           @MinLength(10) @MaxLength(500) notes: string;\n\
           @Length(2, 2) country: string;\n\
           @Length(3) code: string;\n\
           @IsInt() @Min(0) @Max(LIMITS.capacity) capacity: number;\n\
           @Min(-90) @Max(90.5) latitude: number;\n\
           @IsPositive() fee: number;\n\
           @IsNegative() offset: number;\n\
           @ArrayMinSize(1) @ArrayMaxSize(10) tags: string[];\n\
           @ArrayNotEmpty() ids: number[];\n\
           @IsEmail() email: string;\n\
           @IsUrl() website: string;\n\
           @IsUUID('4') id: string;\n\
           @IsDateString() openedAt: string;\n\
           @Matches(/^[A-Z]{2}\\d+$/) ref: string;\n\
           @Matches('^[a-z]+$', 'i') slug: string;\n\
         }",
        &["Shelter"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        shelter["properties"],
        json!({
            "name": {"type": "string", "maxLength": 100},
            "notes": {"type": "string", "minLength": 10, "maxLength": 500},
            "country": {"type": "string", "minLength": 2, "maxLength": 2},
            "code": {"type": "string", "minLength": 3},
            "capacity": {"type": "integer", "minimum": 0, "maximum": 1000},
            "latitude": {"type": "number", "minimum": -90, "maximum": 90.5},
            "fee": {"type": "number", "exclusiveMinimum": 0},
            "offset": {"type": "number", "exclusiveMaximum": 0},
            "tags": {
                "type": "array",
                "items": {"type": "string"},
                "minItems": 1,
                "maxItems": 10
            },
            "ids": {"type": "array", "items": {"type": "number"}, "minItems": 1},
            "email": {"type": "string", "format": "email"},
            "website": {"type": "string", "format": "uri"},
            "id": {"type": "string", "format": "uuid"},
            "openedAt": {"type": "string", "format": "date-time"},
            "ref": {"type": "string", "pattern": "^[A-Z]{2}\\d+$"},
            "slug": {"type": "string"},
        })
    );
}

#[test]
fn each_moves_a_class_validator_constraint_onto_the_elements() {
    let [shelter] = lower_all(
        "",
        "import { IsInt, MaxLength, ArrayMaxSize, Min } from 'class-validator';\n\
         const EACH = { each: true };\n\
         export class Shelter {\n\
           @MaxLength(20, { each: true }) @ArrayMaxSize(10) tags: string[];\n\
           @IsInt({ each: true }) @Min(1, EACH) counts: Set<number>;\n\
           @MaxLength(5, { each: true }) code: string;\n\
           @MaxLength(5, { each: false }) labels: string[];\n\
         }",
        &["Shelter"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        shelter["properties"],
        json!({
            "tags": {
                "type": "array",
                "items": {"type": "string", "maxLength": 20},
                "maxItems": 10
            },
            "counts": {
                "type": "array",
                "items": {"type": "integer", "minimum": 1},
                "uniqueItems": true
            },
            "code": {"type": "string", "maxLength": 5},
            "labels": {"type": "array", "items": {"type": "string"}},
        })
    );
}

#[test]
fn a_class_validator_constraint_skips_a_schema_of_another_type() {
    let [book] = lower_all(
        "export enum Genre { Novel = 'novel' }\n\
         export class Author { name: string; }",
        "import { IsInt, MaxLength, IsEmail, IsDateString, Min } from 'class-validator';\n\
         import { Genre, Author } from './dto';\n\
         export class Book {\n\
           @MaxLength(10) @IsInt() title: string | null;\n\
           @IsInt() @Min(0) pages: number | null;\n\
           @IsDateString() @IsEmail() publishedOn: Date;\n\
           @MaxLength(10) genre: Genre;\n\
           @Min(1) @MaxLength(3) author: Author | null;\n\
           @Min(1) unknown: any;\n\
         }",
        &["Book"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        book["properties"],
        json!({
            "title": {"type": ["string", "null"], "maxLength": 10},
            "pages": {"type": ["integer", "null"], "minimum": 0},
            "publishedOn": {"type": "string", "format": "date-time"},
            "genre": {"$ref": "#/components/schemas/Genre"},
            "author": {"anyOf": [{"$ref": "#/components/schemas/Author"}, {"type": "null"}]},
            "unknown": {},
        })
    );
}

#[test]
fn only_decorators_imported_from_class_validator_constrain_properties() {
    let [book] = lower_with(
        &[
            (
                "validators.ts",
                "export function MaxLength(n: number) { return () => {}; }",
            ),
            (
                "barrel.ts",
                "export { MaxLength as Max } from 'class-validator';",
            ),
        ],
        "import { MaxLength } from './validators';\n\
         import { MinLength as AtLeast } from '@acme/validators';\n\
         import { Max } from './barrel';\n\
         import * as validator from 'class-validator';\n\
         import { IsEmail as Email } from 'class-validator';\n\
         function IsInt() { return () => {}; }\n\
         export class Book {\n\
           @MaxLength(10) a: string;\n\
           @AtLeast(2) b: string;\n\
           @IsInt() c: number;\n\
           @Max(5) d: string;\n\
           @validator.MaxLength(6) e: string;\n\
           @Email() f: string;\n\
         }",
        &["Book"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        book["properties"],
        json!({
            "a": {"type": "string"},
            "b": {"type": "string"},
            "c": {"type": "number"},
            "d": {"type": "string", "maxLength": 5},
            "e": {"type": "string", "maxLength": 6},
            "f": {"type": "string", "format": "email"},
        })
    );
}

#[test]
fn a_hidden_property_type_never_becomes_a_component() {
    let (project, dir) = project_from(&[(
        "dto.ts",
        "export class Secret { value: string; }\n\
         export class Internal { value: string; }\n\
         export class User {\n\
           @Exclude() secret: Secret;\n\
           /** @internal */ internal: Internal;\n\
           name: string;\n\
         }",
    )]);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let (decl_file, sym) = project.resolve(&dir.join("dto.ts"), "User").unwrap();
    let user = ctx.symbol_to_schema(&decl_file, &sym);
    assert_eq!(prop_names(&user), ["name"]);
    assert!(components.schemas.is_empty());
    assert!(components.allocated.is_empty());
}

#[test]
fn untyped_fields_are_inferred_from_their_initialiser() {
    let [widget] = lower_all(
        "",
        "export class Widget {\n\
           a = 1; b = 'x'; c = true; d = -2; e = new Date(); f = `t`;\n\
           g = 0 as number; h = compute(); i;\n\
         }",
        &["Widget"],
    )
    .try_into()
    .unwrap();
    let p = &widget["properties"];
    assert_eq!(p["a"], json!({"type": "number"}));
    assert_eq!(p["b"], json!({"type": "string"}));
    assert_eq!(p["c"], json!({"type": "boolean"}));
    assert_eq!(p["d"], json!({"type": "number"}));
    assert_eq!(p["e"], json!({"type": "string", "format": "date-time"}));
    assert_eq!(p["f"], json!({"type": "string"}));
    assert_eq!(p["g"], json!({"type": "number"}));
    assert_eq!(p["h"], json!({"x-unresolved": "compute()"}));
    assert_eq!(p["i"], json!({}));
}

#[test]
fn a_hidden_override_hides_the_inherited_property() {
    let [user, base, plain] = lower_all(
        "",
        "export class Base { password = ''; name: string; }\n\
         export class User extends Base { @Exclude() password = ''; }\n\
         export class Plain extends Base { extra: string; }",
        &["User", "Base", "Plain"],
    )
    .try_into()
    .unwrap();
    assert_eq!(prop_names(&user["allOf"][0]), ["name"], "got {user}");
    assert_eq!(required_names(&user["allOf"][0]), ["name"]);
    assert_eq!(prop_names(&base), ["password", "name"]);
    assert_eq!(
        plain["allOf"][0],
        json!({"$ref": "#/components/schemas/Base"})
    );
}

#[test]
fn a_hidden_override_hides_a_property_beside_an_unresolved_ancestor() {
    let [user, base] = lower_all(
        "import { External } from '@acme/missing';\n\
         export class Base extends External { password: string; name: string; }",
        "import { Base } from './dto';\n\
         export class User extends Base { @Exclude() password: string; }\n\
         export { Base };",
        &["User", "Base"],
    )
    .try_into()
    .unwrap();
    let parent = &user["allOf"][0];
    assert_eq!(
        parent["allOf"][0],
        json!({"x-unresolved": "External"}),
        "got {user}"
    );
    assert_eq!(prop_names(&parent["allOf"][1]), ["name"]);
    assert_eq!(prop_names(&base["allOf"][1]), ["password", "name"]);
}

#[test]
fn an_optional_override_relaxes_the_inherited_property() {
    let [book, base] = lower_all(
        "",
        "export class Base { name: string; isbn: string; }\n\
         export class Book extends Base { @ApiPropertyOptional() name: string; }",
        &["Book", "Base"],
    )
    .try_into()
    .unwrap();
    assert_eq!(
        prop_names(&book["allOf"][0]),
        ["name", "isbn"],
        "got {book}"
    );
    assert_eq!(required_names(&book["allOf"][0]), ["isbn"]);
    assert_eq!(required_names(&base), ["name", "isbn"]);
}

#[test]
fn an_undefined_initializer_is_no_null_property() {
    let [holder] = lower_all(
        "",
        "export class Holder {\n\
           missing = undefined as undefined;\n\
           constructor(public absent = undefined as undefined) {}\n\
         }",
        &["Holder"],
    )
    .try_into()
    .unwrap();
    assert_eq!(holder["properties"]["missing"], json!({}));
    assert_eq!(holder["properties"]["absent"], json!({}));
}
