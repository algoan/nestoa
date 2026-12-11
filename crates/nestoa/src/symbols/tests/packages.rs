//! Tests of `node_modules` package resolution: `exports`, `typesVersions` and entries.

use super::*;
use crate::symbols::packages::satisfies_ts;

#[test]
fn splits_scoped_and_plain_specifiers() {
    assert_eq!(
        split_package_specifier("@acme/shared-dto/books"),
        ("@acme/shared-dto".to_string(), "books".to_string())
    );
    assert_eq!(
        split_package_specifier("@acme/shared-dto"),
        ("@acme/shared-dto".to_string(), String::new())
    );
    assert_eq!(
        split_package_specifier("lodash/fp"),
        ("lodash".to_string(), "fp".to_string())
    );
    assert_eq!(package_name("lodash"), "lodash");
}

#[test]
fn resolves_package_types_via_exports_and_subpath() {
    let dir = std::env::temp_dir().join(format!("nestoa-pkg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pkg = dir.join("node_modules/@scope/lib");
    std::fs::create_dir_all(pkg.join("dist/sub")).unwrap();
    std::fs::write(
        pkg.join("package.json"),
        r#"{
            "name": "@scope/lib",
            "exports": {
                ".": { "types": "./dist/index.d.ts", "default": "./dist/index.js" },
                "./sub": { "types": "./dist/sub/index.d.ts" }
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        pkg.join("dist/index.d.ts"),
        "export interface Root { a: string; }",
    )
    .unwrap();
    std::fs::write(
        pkg.join("dist/sub/index.d.ts"),
        "export interface Sub { b: number; }",
    )
    .unwrap();

    // A consumer file sitting next to node_modules.
    let consumer = dir.join("src/file.ts");
    std::fs::create_dir_all(consumer.parent().unwrap()).unwrap();
    std::fs::write(&consumer, "").unwrap();

    let root = Resolver::default()
        .package_types(&consumer, "@scope/lib")
        .expect("bare import");
    assert!(root.ends_with("dist/index.d.ts"), "got {:?}", root);
    let sub = Resolver::default()
        .package_types(&consumer, "@scope/lib/sub")
        .expect("subpath import");
    assert!(sub.ends_with("dist/sub/index.d.ts"), "got {:?}", sub);
}

#[test]
fn resolver_reads_a_package_once_for_every_importer() {
    let consumer = package("memo", r#"{ "types": "./index.d.ts" }"#, &["index.d.ts"]);
    let nested = consumer.parent().unwrap().join("deep/file.ts");
    std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
    let resolver = Resolver::default();
    let first = resolver.package_types(&consumer, "lib").expect("resolved");

    let pkg = consumer
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("node_modules");
    std::fs::remove_dir_all(pkg).unwrap();
    assert_eq!(resolver.package_types(&nested, "lib"), Some(first));
    assert_eq!(resolver.relative(&consumer, "./gone"), None);
    std::fs::write(consumer.with_file_name("gone.ts"), "").unwrap();
    assert_eq!(resolver.relative(&consumer, "./gone"), None);
}

#[test]
fn exports_patterns_match_like_node() {
    let consumer = package(
        "exports",
        r#"{ "exports": {
            "./*": { "types": "./dist/*.d.ts" },
            "./*.js": { "types": "./js/*.d.ts" },
            "./deep/*": { "types": "./types/deep/*.d.ts" },
            "./hidden/*": null
        } }"#,
        &[
            "dist/a.d.ts",
            "types/deep/b.d.ts",
            "hidden/c.d.ts",
            "js/d.d.ts",
        ],
    );
    // Same prefix: the longer pattern wins, whatever the key order.
    assert_eq!(
        resolved(&consumer, "lib/d.js").as_deref(),
        Some("js/d.d.ts")
    );
    assert_eq!(resolved(&consumer, "lib/a").as_deref(), Some("dist/a.d.ts"));
    assert_eq!(
        resolved(&consumer, "lib/deep/b").as_deref(),
        Some("types/deep/b.d.ts")
    );
    // `null` excludes the subpath from `exports`; the plain layout still applies.
    assert_eq!(
        resolved(&consumer, "lib/hidden/c").as_deref(),
        Some("hidden/c.d.ts")
    );

    let versioned = package(
        "versioned",
        r#"{ "exports": { ".": {
            "types@<4.0": "./old.d.ts",
            "types@>=5.9": "./new.d.ts",
            "types": "./main.d.ts"
        } } }"#,
        &["old.d.ts", "new.d.ts", "main.d.ts"],
    );
    assert_eq!(resolved(&versioned, "lib").as_deref(), Some("new.d.ts"));

    let blocked = package(
        "blocked",
        r#"{ "typings": "./legacy.d.ts", "exports": { ".": {
            "types@>=5.9": null,
            "types": "./main.d.ts"
        } } }"#,
        &["legacy.d.ts", "main.d.ts"],
    );
    assert_eq!(resolved(&blocked, "lib").as_deref(), Some("legacy.d.ts"));

    // A `null` blocks the entry from inside an array or a nested condition too.
    let nested = package(
        "nested",
        r#"{ "typings": "./legacy.d.ts", "exports": {
            ".": { "import": { "types@>=5.9": null }, "types": "./main.d.ts" },
            "./arr": [null, "./main.d.ts"]
        } }"#,
        &["legacy.d.ts", "main.d.ts"],
    );
    assert_eq!(resolved(&nested, "lib").as_deref(), Some("legacy.d.ts"));
    assert_eq!(resolved(&nested, "lib/arr"), None);

    let ordered = package(
        "ordered",
        r#"{ "exports": { ".": {
            "browser": "./browser.d.ts",
            "import": { "types": "./esm.d.ts" },
            "types": "./main.d.ts"
        } } }"#,
        &["browser.d.ts", "esm.d.ts", "main.d.ts"],
    );
    assert_eq!(resolved(&ordered, "lib").as_deref(), Some("esm.d.ts"));

    let sugar = package(
        "sugar",
        r#"{ "exports": { "types": "./main.d.ts" } }"#,
        &["main.d.ts"],
    );
    assert_eq!(resolved(&sugar, "lib").as_deref(), Some("main.d.ts"));
}

#[test]
fn javascript_targets_resolve_to_their_declarations() {
    let substituted = package(
        "substituted",
        r#"{ "exports": {
            ".": { "import": "./dist/index.js", "types": "./legacy/index.d.ts" },
            "./esm": { "import": "./esm/index.mjs", "require": "./cjs/index.cjs" },
            "./cjs": { "import": "./esm/missing.mjs", "require": "./cjs/index.cjs" },
            "./gone": { "types": "./missing.d.ts", "default": "./dist/index.js" },
            "./*": "./dist/*.js"
        } }"#,
        &[
            "dist/index.d.ts",
            "legacy/index.d.ts",
            "esm/index.d.mts",
            "cjs/index.d.cts",
            "dist/a.d.ts",
        ],
    );
    for (specifier, expected) in [
        ("lib", "dist/index.d.ts"),
        ("lib/esm", "esm/index.d.mts"),
        ("lib/cjs", "cjs/index.d.cts"),
        ("lib/gone", "dist/index.d.ts"),
        ("lib/a", "dist/a.d.ts"),
    ] {
        assert_eq!(
            resolved(&substituted, specifier).as_deref(),
            Some(expected),
            "{specifier}"
        );
    }

    // `.d.cts` names its own format, so the `require` branch is the one that applies.
    let importer = substituted.with_file_name("file.cts");
    std::fs::write(&importer, "").unwrap();
    assert_eq!(
        resolved(&importer, "lib/esm").as_deref(),
        Some("cjs/index.d.cts")
    );

    let main = package(
        "main",
        r#"{ "main": "./lib/index.js" }"#,
        &["lib/index.d.ts", "lib/sub.d.ts"],
    );
    assert_eq!(resolved(&main, "lib").as_deref(), Some("lib/index.d.ts"));
    assert_eq!(
        resolved(&main, "lib/lib/sub.js").as_deref(),
        Some("lib/sub.d.ts")
    );

    let versioned_main = package(
        "versioned-main",
        r#"{ "main": "./lib/index.js", "typesVersions": { "*": { "*": ["ts/*"] } } }"#,
        &["ts/index.d.ts", "ts/lib/index.d.ts"],
    );
    assert_eq!(
        resolved(&versioned_main, "lib").as_deref(),
        Some("ts/lib/index.d.ts")
    );

    // A declared but missing entry falls back to `index.d.ts`, never to `main`.
    let missing = package(
        "missing",
        r#"{ "types": "./gone.d.ts", "main": "./lib/index.js" }"#,
        &["index.d.ts", "lib/index.d.ts"],
    );
    assert_eq!(resolved(&missing, "lib").as_deref(), Some("index.d.ts"));

    let dir = main.parent().unwrap();
    for (rel, specifier) in [("dto.ts", "./dto.js"), ("esm.d.mts", "./esm.mjs")] {
        std::fs::write(dir.join(rel), "").unwrap();
        let found = Resolver::default()
            .relative(&main, specifier)
            .expect(specifier);
        assert!(found.ends_with(rel), "{specifier}: {found:?}");
    }
}

#[test]
fn types_versions_remap_the_root_entry() {
    let consumer = package(
        "root",
        r#"{ "types": "./index.d.ts", "typesVersions": { ">=4.0": { "*": ["ts4/*"] } } }"#,
        &["index.d.ts", "ts4/index.d.ts"],
    );
    assert_eq!(
        resolved(&consumer, "lib").as_deref(),
        Some("ts4/index.d.ts")
    );
}

#[test]
fn types_versions_ranges() {
    for (range, holds) in [
        ("*", true),
        (">=4.2", true),
        ("<4.0", false),
        (">=3.1 <4.0 || >=5", true),
        ("~5.9", true),
        ("~5.8", false),
        ("^5.1", true),
        ("^4.9", false),
        ("5.x", true),
        ("5.9", true),
        ("4", false),
        (">5", false),
        (">5.8", true),
        (">5.9", false),
        ("<=5", true),
        ("<=5.8", false),
        (">5.9.0", false),
        ("<=5.9.0", true),
        ("latest", false),
    ] {
        assert_eq!(satisfies_ts(range), holds, "{range}");
    }
}

#[test]
fn types_versions_patterns_and_fallback_targets() {
    let consumer = package(
        "versions",
        r#"{ "typesVersions": {
            "<4.0": { "*": ["legacy/*"] },
            ">=4.2": {
                "sub/*": ["missing/*", "types/sub/*"],
                "*": ["dist/*"]
            }
        } }"#,
        &[
            "dist/a.d.ts",
            "dist/dir/index.d.ts",
            "types/sub/b.d.ts",
            "legacy/a.d.ts",
        ],
    );
    // `<4.0` comes first but is for an older TypeScript.
    assert_eq!(resolved(&consumer, "lib/a").as_deref(), Some("dist/a.d.ts"));
    assert_eq!(
        resolved(&consumer, "lib/dir").as_deref(),
        Some("dist/dir/index.d.ts")
    );
    assert_eq!(
        resolved(&consumer, "lib/sub/b").as_deref(),
        Some("types/sub/b.d.ts")
    );
}
