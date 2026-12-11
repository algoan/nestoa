//! Tests of component naming, deduplication and components referred back to.

use super::*;

#[test]
fn same_name_different_shape_gets_parent_prefix() {
    // Two distinct `Identity` declarations with different shapes, each
    // reached through a different parent type.
    let (project, dir) = project_from(&[
        (
            "pd_identity.ts",
            "export interface Identity { name: string; }",
        ),
        (
            "party_identity.ts",
            "export interface Identity { siren: string; }",
        ),
        (
            "personal_details.ts",
            "import { Identity } from './pd_identity';\nexport interface PersonalDetails { identity: Identity; }",
        ),
        (
            "party.ts",
            "import { Identity } from './party_identity';\nexport interface Party { identity: Identity; }",
        ),
        (
            "root.ts",
            "import { PersonalDetails } from './personal_details';\nimport { Party } from './party';\nexport interface Root { personalDetails: PersonalDetails; party: Party; }",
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
    let root_file = dir.join("root.ts");
    let (decl_file, sym) = project.resolve(&root_file, "Root").expect("resolve Root");
    ctx.component_ref(&decl_file, "Root", &sym);

    // First-seen Identity keeps the bare name; the second is prefixed with
    // its owner (Party).
    let pd = &ctx.components.schemas["PersonalDetails"];
    assert_eq!(ref_name(pd, "identity"), "Identity");
    let party = &ctx.components.schemas["Party"];
    assert_eq!(ref_name(party, "identity"), "PartyIdentity");
    // The two components keep their distinct shapes.
    assert!(
        ctx.components.schemas["Identity"]["properties"]
            .get("name")
            .is_some()
    );
    assert!(
        ctx.components.schemas["PartyIdentity"]["properties"]
            .get("siren")
            .is_some()
    );
}

#[test]
fn same_name_identical_shape_is_deduped() {
    // Two distinct `Identity` declarations that happen to be structurally
    // identical collapse onto a single component.
    let (project, dir) = project_from(&[
        (
            "a_identity.ts",
            "export interface Identity { name: string; }",
        ),
        (
            "b_identity.ts",
            "export interface Identity { name: string; }",
        ),
        (
            "a.ts",
            "import { Identity } from './a_identity';\nexport interface A { identity: Identity; }",
        ),
        (
            "b.ts",
            "import { Identity } from './b_identity';\nexport interface B { identity: Identity; }",
        ),
        (
            "root.ts",
            "import { A } from './a';\nimport { B } from './b';\nexport interface Root { a: A; b: B; }",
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
    let root_file = dir.join("root.ts");
    let (decl_file, sym) = project.resolve(&root_file, "Root").expect("resolve Root");
    ctx.component_ref(&decl_file, "Root", &sym);

    // No prefixed duplicate was created; both parents point at one Identity.
    assert!(!ctx.components.schemas.contains_key("BIdentity"));
    assert_eq!(
        ref_name(&ctx.components.schemas["A"], "identity"),
        "Identity"
    );
    assert_eq!(
        ref_name(&ctx.components.schemas["B"], "identity"),
        "Identity"
    );
}

#[test]
fn same_declaration_referenced_twice_is_one_component() {
    // The same declaration reached from two properties is emitted once and
    // never prefixed.
    let (project, dir) = project_from(&[
        ("account.ts", "export interface Account { id: string; }"),
        (
            "root.ts",
            "import { Account } from './account';\nexport interface Root { primary: Account; secondary: Account; }",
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
    let root_file = dir.join("root.ts");
    let (decl_file, sym) = project.resolve(&root_file, "Root").expect("resolve Root");
    ctx.component_ref(&decl_file, "Root", &sym);

    let root = &ctx.components.schemas["Root"];
    assert_eq!(ref_name(root, "primary"), "Account");
    assert_eq!(ref_name(root, "secondary"), "Account");
    assert_eq!(
        ctx.components
            .schemas
            .keys()
            .filter(|k| k.ends_with("Account"))
            .count(),
        1
    );
}

#[test]
fn a_chain_of_keyword_aliases_lowers_each_alias_once() {
    let chain: String = (0..40)
        .map(|i| format!("export type A{i} = A{n} | A{n};\n", n = i + 1))
        .chain(["export type A40 = void;\nexport class Holder { a?: A0; }".to_string()])
        .collect();
    let (_, schemas) = lower_component(&chain, &chain, "Holder");
    assert_eq!(schemas.keys().collect::<Vec<_>>(), ["Holder"]);
    assert_eq!(schemas["Holder"]["properties"]["a"], json!({}));
}

#[test]
fn a_chain_of_keyword_instances_lowers_each_instance_once() {
    let chain: String = (1..=40)
        .map(|i| format!("export type A{i}<T> = A{p}<T> | A{p}<T>;\n", p = i - 1))
        .chain(["export type A0<T> = Extract<T, number>;\n\
                 export class Holder { never?: A40<string>; }"
            .to_string()])
        .collect();
    let (_, schemas) = lower_component(&chain, &chain, "Holder");
    assert_eq!(schemas.keys().collect::<Vec<_>>(), ["Holder"]);
    assert_eq!(schemas["Holder"]["properties"]["never"], json!({"not": {}}));
}

#[test]
fn a_component_referred_back_to_is_not_deduplicated_away() {
    let (project, dir) = project_from(&[
        ("a.ts", "export type Missing = unknown;"),
        (
            "b.ts",
            "export type Missing = Extract<Box, string> | undefined;\n\
             export interface Box { value?: Missing; }\n\
             export interface Root { missing?: Missing; }",
        ),
        (
            "main.ts",
            "import { Missing } from './a';\n\
             import { Root } from './b';\n\
             export interface Holder { unknown: Missing; root: Root; }",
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
    let (decl_file, sym) = project.resolve(&dir.join("main.ts"), "Holder").unwrap();
    ctx.component_ref(&decl_file, "Holder", &sym);
    let text = serde_json::to_string(&components.schemas).unwrap();
    for target in text.split("#/components/schemas/").skip(1) {
        let name = &target[..target.find('"').unwrap()];
        assert!(
            components.schemas.contains_key(name),
            "dangling {name}: {text}"
        );
    }
}

#[test]
fn a_keyword_instance_referred_back_to_is_no_null_component() {
    let (_, schemas) = lower_component(
        "export type Missing<T> = Extract<Box<T>, string> | undefined;\n\
         export interface Box<T> { value?: Missing<T>; }",
        "import { Missing } from './dto';\n\
         export interface Holder { missing?: Missing<string>; }",
        "Holder",
    );
    assert!(
        !serde_json::to_string(&schemas).unwrap().contains("null"),
        "{schemas:?}"
    );
}

#[test]
fn a_keyword_alias_referred_back_to_stays_a_component() {
    let (_, schemas) = lower_component(
        "export type Nothing = Extract<Box, string>;\n\
         export interface Box { value?: Nothing; }",
        "import { Nothing, Box } from './dto';\n\
         export interface Holder { nothing?: Nothing; box: Box; }",
        "Holder",
    );
    assert_eq!(
        schemas["Box"]["properties"]["value"],
        json!({"$ref": "#/components/schemas/Nothing"})
    );
    assert_eq!(schemas["Nothing"], json!({"not": {}}));
}
