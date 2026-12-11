//! Tests of symbol, import, barrel, namespace and alias resolution.

use super::*;

#[test]
fn directory_imports_resolve_to_their_index_from_a_canonical_path() {
    let (dir, project) = project(
        "directory-index",
        &[
            ("src/app.ts", "import { Author } from './models';"),
            (
                "src/models/index.ts",
                "export class Author { name: string; }",
            ),
        ],
    );
    assert_eq!(
        module_file(&dir.join("src").join("models")),
        Some(dir.join("src").join("models").join("index.ts"))
    );
    assert_eq!(
        resolved_name(&project, &dir.join("src").join("app.ts"), "Author").as_deref(),
        Some("Author")
    );
}

#[test]
fn tsconfig_paths_never_apply_to_relative_specifiers() {
    let (dir, mut project) = project(
        "relative-paths",
        &[
            ("src/app.ts", "import { Ghost } from './ghost';"),
            (
                "src/types/ghost.ts",
                "export interface Ghost { a: string; }",
            ),
            (
                "tsconfig.json",
                r#"{ "compilerOptions": { "paths": { "*": ["src/types/*"] } } }"#,
            ),
        ],
    );
    project.tsconfig_paths = crate::tsconfig::load_tsconfig_paths(&dir, None);
    assert!(project.resolve_alias("ghost").is_some());
    assert_eq!(
        resolved_name(&project, &dir.join("src/app.ts"), "Ghost"),
        None
    );
}

#[test]
fn default_imports_and_exports_resolve() {
    let (dir, project) = project(
        "default",
        &[
            ("a.dto.ts", "export default class Account { id: string; }"),
            (
                "card.ts",
                "export default interface Card { last4: string; }",
            ),
            (
                "plain.ts",
                "class Plain { p: string; }\nexport default Plain;",
            ),
            (
                "legacy.d.ts",
                "declare class Legacy { l: string; }\nexport = Legacy;",
            ),
            (
                "barrel.ts",
                "export { default as Owner } from './a.dto';\nexport { default } from './card';",
            ),
            (
                "app.ts",
                "import Acc from './a.dto';\nimport C from './card';\nimport P from './plain';\n\
                 import L from './legacy';\nimport Def, { Owner } from './barrel';",
            ),
        ],
    );
    let app = dir.join("app.ts");
    let names: Vec<_> = ["Acc", "C", "P", "L", "Owner", "Def"]
        .iter()
        .map(|n| resolved_name(&project, &app, n))
        .collect();
    assert_eq!(
        names,
        ["Account", "Card", "Plain", "Legacy", "Account", "Card"].map(|n| Some(n.to_string()))
    );
}

#[test]
fn importers_see_only_what_a_module_exports() {
    let (dir, project) = project(
        "exported",
        &[
            ("real.ts", "export interface Hidden { real: string; }"),
            (
                "barrel.ts",
                "interface Hidden { wrong: string; }\nexport * from './real';\n\
                 const LIMIT = 1;\nexport * from './limits';",
            ),
            ("limits.ts", "export const LIMIT = 2;"),
            ("app.ts", "import { Hidden, LIMIT } from './barrel';"),
            ("ambient.d.ts", "declare class Ambient { a: string; }"),
            ("uses-ambient.ts", "import { Ambient } from './ambient';"),
        ],
    );
    let app = dir.join("app.ts");
    let (file, _) = project.resolve(&app, "Hidden").expect("Hidden resolves");
    assert_eq!(file, dir.join("real.ts"));
    let (file, _) = project
        .resolve_const(&app, "LIMIT")
        .expect("LIMIT resolves");
    assert_eq!(file, dir.join("limits.ts"));
    assert_eq!(
        resolved_name(&project, &dir.join("uses-ambient.ts"), "Ambient"),
        Some("Ambient".to_string())
    );
    // Inside its own module, the local declaration still wins.
    let (file, _) = project.resolve(&dir.join("barrel.ts"), "Hidden").unwrap();
    assert_eq!(file, dir.join("barrel.ts"));
}

#[test]
fn an_interface_merged_into_a_class_keeps_the_class() {
    let (dir, project) = project(
        "class-merge",
        &[(
            "dto.ts",
            "export class Foo { a: string; }\nexport interface Foo { b: string; }",
        )],
    );
    assert!(matches!(
        project.resolve(&dir.join("dto.ts"), "Foo"),
        Some((_, Symbol::Class(_)))
    ));
}

#[test]
fn namespace_members_resolve() {
    let (dir, project) = project(
        "namespace",
        &[
            (
                "types.ts",
                "export namespace Types {\n\
                   export interface Result { ok: boolean; }\n\
                   interface Hidden { h: string; }\n\
                   export namespace Inner { export enum Status { A = 'a' } }\n\
                 }\n\
                 export namespace Types { export type Extra = string; }",
            ),
            (
                "ambient.d.ts",
                "export declare namespace Api { interface Page { n: number; } }",
            ),
            (
                "app.ts",
                "import { Types } from './types';\nimport * as T from './types';\n\
                 import { Api } from './ambient';",
            ),
        ],
    );
    let app = dir.join("app.ts");
    let names: Vec<_> = [
        "Types.Result",
        "Types.Extra",
        "Types.Inner.Status",
        "T.Types.Result",
        "Api.Page",
        "Types.Hidden",
    ]
    .iter()
    .map(|n| resolved_name(&project, &app, n))
    .collect();
    assert_eq!(
        names,
        [
            Some("Result"),
            Some("Extra"),
            Some("Status"),
            Some("Result"),
            Some("Page"),
            None
        ]
        .map(|n| n.map(String::from))
    );
}

#[test]
fn symbols_share_the_parsed_declarations() {
    let dir = std::env::temp_dir().join(format!("nestoa-shared-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("dto.ts");
    std::fs::write(
        &file,
        "import { X } from './x';\n\
         export default class Account<T> { id: string; }\n\
         export interface Owner { name: string; }\n\
         type Id = string;\n\
         export enum Kind { A = 'a' }\n",
    )
    .unwrap();
    let mut project = Project::default();
    project.add(
        crate::parse::ParsingContext::default()
            .parse_file(&file)
            .unwrap(),
    );

    let Some((_, Symbol::Class(class))) = project.resolve(&file, "Account") else {
        panic!("default-exported class");
    };
    assert!(class.type_params.is_some());
    let names: Vec<_> = ["Account", "Owner", "Id", "Kind"]
        .iter()
        .map(|n| project.resolve(&file, n).map(|(_, s)| s.name()))
        .collect();
    assert_eq!(
        names,
        ["Account", "Owner", "Id", "Kind"].map(|n| Some(n.to_string()))
    );
}
