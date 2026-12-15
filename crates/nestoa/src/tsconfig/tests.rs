//! Unit tests of the `tsconfig` module.

use super::*;

#[test]
fn matches_exact_and_wildcard_patterns() {
    assert_eq!(
        match_pattern("@acme/core", "@acme/core"),
        Some(String::new())
    );
    assert_eq!(match_pattern("@acme/core", "@acme/other"), None);
    assert_eq!(
        match_pattern("@acme/raw/*", "@acme/raw/books"),
        Some("books".to_string())
    );
    assert_eq!(match_pattern("@acme/raw/*", "@acme/other/x"), None);
}

#[test]
fn strips_comments_and_trailing_commas() {
    let src = r#"{
        // a line comment
        "compilerOptions": {
            "baseUrl": ".", /* block */
            "paths": { "a": ["b"], },
        },
    }"#;
    let parsed: serde_json::Value = serde_json::from_str(&strip_jsonc(src)).unwrap();
    assert_eq!(parsed["compilerOptions"]["baseUrl"], ".");
}

/// Write `files` under a fresh temp dir and return it.
fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nestoa-tsc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (rel, body) in files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    dir.canonicalize().unwrap()
}

#[test]
fn the_longest_matching_prefix_wins() {
    let dir = tree(
        "prefix",
        &[
            ("libs/any/x.ts", ""),
            ("libs/core/x.ts", ""),
            ("libs/exact.ts", ""),
            (
                "tsconfig.json",
                r#"{ "compilerOptions": { "paths": {
                    "@acme/*": ["libs/any/*"],
                    "@acme/core/*": ["libs/core/*"],
                    "@acme/core/exact": ["libs/exact.ts"]
                } } }"#,
            ),
        ],
    );
    let paths = load_tsconfig_paths(&dir, None).unwrap();
    assert_eq!(
        paths.resolve("@acme/core/x"),
        Some(dir.join("libs/core/x.ts"))
    );
    assert_eq!(paths.resolve("@acme/x"), Some(dir.join("libs/any/x.ts")));
    assert_eq!(
        paths.resolve("@acme/core/exact"),
        Some(dir.join("libs/exact.ts"))
    );
    // The best pattern's targets are the only ones tried.
    assert_eq!(paths.resolve("@acme/core/missing"), None);
}

#[test]
fn extends_arrays_packages_and_an_inherited_base_url() {
    let dir = tree(
        "extends",
        &[
            ("src/lib/index.ts", ""),
            ("other/lib/index.ts", ""),
            (
                "node_modules/@tsconfig/base/package.json",
                r#"{ "name": "@tsconfig/base", "tsconfig": "base.json" }"#,
            ),
            (
                "node_modules/@tsconfig/base/base.json",
                r#"{ "compilerOptions": { "strict": true } }"#,
            ),
            (
                "first.json",
                r#"{ "compilerOptions": { "baseUrl": "other" } }"#,
            ),
            (
                "second.json",
                r#"{ "compilerOptions": { "baseUrl": "src" } }"#,
            ),
            (
                "svc/tsconfig.json",
                r#"{
                    "extends": ["@tsconfig/base", "../first.json", "../second"],
                    "compilerOptions": { "paths": { "@lib": ["lib"] } }
                }"#,
            ),
        ],
    );
    let paths = load_tsconfig_paths(&dir.join("svc"), None).unwrap();
    // `paths` resolve against the `baseUrl` of the last config extended.
    assert_eq!(paths.resolve("@lib"), Some(dir.join("src/lib/index.ts")));
}

#[test]
fn paths_without_a_base_url_resolve_from_their_config() {
    let dir = tree(
        "nobase",
        &[
            ("base/lib.ts", ""),
            (
                "base/tsconfig.json",
                r#"{ "compilerOptions": { "paths": { "@lib": ["./lib"] } } }"#,
            ),
            (
                "svc/tsconfig.json",
                r#"{ "extends": "../base/tsconfig.json" }"#,
            ),
        ],
    );
    let paths = load_tsconfig_paths(&dir.join("svc"), None).unwrap();
    assert_eq!(paths.resolve("@lib"), Some(dir.join("base/lib.ts")));
}

#[test]
fn resolves_alias_chain_via_extends() {
    let dir = std::env::temp_dir().join(format!("nestoa-tsc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("svc")).unwrap();
    std::fs::create_dir_all(dir.join("libs/core/src")).unwrap();
    std::fs::write(
        dir.join("libs/core/src/index.ts"),
        "export interface Core { a: string; }",
    )
    .unwrap();
    std::fs::write(
        dir.join("tsconfig.base.json"),
        r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@acme/core": ["libs/core/src/index.ts"] } } }"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("svc/tsconfig.json"),
        r#"{ "extends": "../tsconfig.base.json", "compilerOptions": { "strict": true } }"#,
    )
    .unwrap();

    let paths = load_tsconfig_paths(&dir.join("svc"), None).expect("load");
    assert_eq!(paths.len(), 1);
    let resolved = paths.resolve("@acme/core").expect("resolve alias");
    assert!(
        resolved.ends_with("libs/core/src/index.ts"),
        "got {:?}",
        resolved
    );
    assert!(paths.resolve("@acme/missing").is_none());
}

#[test]
fn config_dir_is_the_directory_of_the_starting_config() {
    let dir = tree(
        "config-dir",
        &[
            ("svc/src/dto/index.ts", ""),
            (
                "tsconfig.base.json",
                r#"{ "compilerOptions": { "paths": { "@dto": ["${configDir}/src/dto"] } } }"#,
            ),
            (
                "svc/tsconfig.json",
                r#"{ "extends": "../tsconfig.base.json" }"#,
            ),
        ],
    );
    let paths = load_tsconfig_paths(&dir.join("svc"), None).unwrap();
    assert_eq!(
        paths.resolve("@dto"),
        Some(dir.join("svc/src/dto/index.ts"))
    );
}

#[test]
fn a_missing_explicit_tsconfig_or_extends_target_warns() {
    crate::diag::take_warnings();
    let dir = tree(
        "missing",
        &[("tsconfig.json", r#"{ "extends": "./nope.json" }"#)],
    );
    assert!(load_tsconfig_paths(&dir, None).is_none());
    let warnings = crate::diag::take_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("nope.json"), "{warnings:?}");

    let complete = tree(
        "missing-after-paths",
        &[(
            "tsconfig.json",
            r#"{ "extends": "./nope.json", "compilerOptions": { "baseUrl": ".", "paths": { "a": ["b"] } } }"#,
        )],
    );
    assert!(load_tsconfig_paths(&complete, None).is_some());
    let warnings = crate::diag::take_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("nope.json"), "{warnings:?}");

    assert!(load_tsconfig_paths(&dir, Some(Path::new("absent.json"))).is_none());
    let warnings = crate::diag::take_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("absent.json"), "{warnings:?}");

    let empty = tree("no-tsconfig", &[("src/app.ts", "")]);
    assert!(load_tsconfig_paths(&empty, None).is_none());
    assert_eq!(crate::diag::take_warnings(), Vec::<String>::new());
}

mod properties {
    //! Property tests of the JSONC reader and the `paths` pattern matcher.

    use super::*;
    use proptest::prelude::*;
    use serde_json::Value;

    fn json_value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::Bool),
            any::<i32>().prop_map(Value::from),
            // Strings holding comment markers, commas, brackets and escapes.
            "([a-z/*,\"\\\\ \\]}]|//|/\\*|\\*/){0,8}".prop_map(Value::String),
        ];
        leaf.prop_recursive(4, 32, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                prop::collection::vec(("[a-z/*]{0,4}", inner), 0..4)
                    .prop_map(|entries| Value::Object(entries.into_iter().collect())),
            ]
        })
    }

    /// What JSONC allows between two tokens.
    fn gap() -> impl Strategy<Value = &'static str> {
        prop::sample::select(vec![
            "",
            " ",
            "\n",
            "// c\n",
            "//\n",
            "/* c */",
            "/** a * b **/",
            "/*/ x */",
        ])
    }

    /// `v` written as JSONC, taking the gaps between tokens from `gaps` in
    /// turn; a list of even length keeps a trailing comma.
    fn render(v: &Value, gaps: &mut impl Iterator<Item = &'static str>, out: &mut String) {
        out.push_str(gaps.next().unwrap_or(""));
        match v {
            Value::Array(items) => {
                out.push('[');
                for item in items {
                    render(item, gaps, out);
                    out.push(',');
                }
                if items.len() % 2 == 1 {
                    out.pop();
                }
                out.push_str(gaps.next().unwrap_or(""));
                out.push(']');
            }
            Value::Object(map) => {
                out.push('{');
                for (key, item) in map {
                    out.push_str(gaps.next().unwrap_or(""));
                    out.push_str(&serde_json::to_string(key).unwrap());
                    out.push_str(gaps.next().unwrap_or(""));
                    out.push(':');
                    render(item, gaps, out);
                    out.push(',');
                }
                if map.len() % 2 == 1 {
                    out.pop();
                }
                out.push_str(gaps.next().unwrap_or(""));
                out.push('}');
            }
            scalar => out.push_str(&serde_json::to_string(scalar).unwrap()),
        }
        out.push_str(gaps.next().unwrap_or(""));
    }

    proptest! {
        #[test]
        fn strip_jsonc_recovers_the_json(
            v in json_value(),
            gaps in prop::collection::vec(gap(), 0..64),
        ) {
            let mut jsonc = String::new();
            render(&v, &mut gaps.into_iter().cycle(), &mut jsonc);
            let parsed: Value = serde_json::from_str(&strip_jsonc(&jsonc))
                .map_err(|e| TestCaseError::fail(format!("{e}: {jsonc}")))?;
            prop_assert_eq!(parsed, v);
        }

        #[test]
        fn a_wildcard_pattern_captures_what_it_wraps(
            prefix in "[@a-z/]{0,5}",
            suffix in "[a-z./]{0,4}",
            middle in "\\PC{0,6}",
        ) {
            let specifier = format!("{prefix}{middle}{suffix}");
            let captured = match_pattern(&format!("{prefix}*{suffix}"), &specifier).unwrap();
            prop_assert_eq!(format!("{prefix}{captured}{suffix}"), specifier);
        }
    }
}
