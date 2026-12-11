//! Tests of global prefix and URI versioning detection.

use super::*;
use crate::parse::ParsingContext;

fn project_from(root: &Path, files: &[(&str, &str)]) -> Project {
    let parser = ParsingContext::default();
    let mut project = Project::default();
    for (rel, body) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        project.add(parser.parse_file(&path).unwrap());
    }
    project
}

fn files(project: &Project) -> Vec<PathBuf> {
    project.files.keys().cloned().collect()
}

fn temp_root(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nestoa-gp-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

#[test]
fn detects_string_literal() {
    let root = temp_root("lit");
    let project = project_from(
        &root,
        &[(
            "src/main.ts",
            "async function bootstrap() { app.setGlobalPrefix('api'); }",
        )],
    );
    assert_eq!(
        detect(&project, &files(&project), &root, true)
            .prefix
            .as_deref(),
        Some("api")
    );
}

#[test]
fn detects_local_const() {
    let root = temp_root("const");
    let project = project_from(
        &root,
        &[(
            "src/main.ts",
            "const globalPrefix: string = 'v2';\nasync function bootstrap() { app.setGlobalPrefix(globalPrefix); }",
        )],
    );
    assert_eq!(
        detect(&project, &files(&project), &root, true)
            .prefix
            .as_deref(),
        Some("v2")
    );
}

#[test]
fn detects_node_config_member() {
    let root = temp_root("nodeconfig");
    std::fs::create_dir_all(root.join("config")).unwrap();
    std::fs::write(
        root.join("config/default.json"),
        r#"{ "globalPrefix": "v2" }"#,
    )
    .unwrap();
    let project = project_from(
        &root,
        &[(
            "src/main.ts",
            "import { config } from 'node-config-ts';\nasync function bootstrap() { app.setGlobalPrefix(config.globalPrefix); }",
        )],
    );
    assert_eq!(
        detect(&project, &files(&project), &root, true)
            .prefix
            .as_deref(),
        Some("v2")
    );
}

#[test]
fn ignores_unrelated_member() {
    let root = temp_root("unrelated");
    let project = project_from(
        &root,
        &[(
            "src/main.ts",
            "import { settings } from './local';\nasync function bootstrap() { app.setGlobalPrefix(settings.prefix); }",
        )],
    );
    assert_eq!(detect(&project, &files(&project), &root, true).prefix, None);
}

#[test]
fn only_entry_files_are_scanned_and_main_ts_comes_first() {
    let root = temp_root("entry");
    let project = project_from(
        &root,
        &[
            ("libs/testing/src/index.ts", "app.setGlobalPrefix('e2e');"),
            ("src/a-setup.ts", "app.setGlobalPrefix('setup');"),
            ("src/main.ts", "app.setGlobalPrefix('api');"),
        ],
    );
    let entry = [root.join("src/a-setup.ts"), root.join("src/main.ts")];
    assert_eq!(
        detect(&project, &entry, &root, true).prefix.as_deref(),
        Some("api")
    );
    assert_eq!(
        detect(&project, &entry[..1], &root, true).prefix.as_deref(),
        Some("setup")
    );
}

#[test]
fn detects_uri_versioning() {
    let root = temp_root("versioning");
    let project = project_from(
        &root,
        &[(
            "src/main.ts",
            "app.enableVersioning({ type: VersioningType.URI, prefix: 'ver', defaultVersion: ['1', VERSION_NEUTRAL] });",
        )],
    );
    let versioning = detect(&project, &files(&project), &root, true)
        .versioning
        .expect("URI versioning");
    assert_eq!(versioning.prefix, "ver");
    assert_eq!(versioning.default_versions, [Some("1".to_string()), None]);
    assert_eq!(versioning.segment(&Some("2".into())), "ver2");
    let consts = temp_root("versioning-const");
    let project = project_from(
        &consts,
        &[(
            "src/main.ts",
            "const VERSIONS = ['1', Nest.VERSION_NEUTRAL] satisfies VersionValue[];\nconst NO_PREFIX = false;\n\
             app.enableVersioning({ prefix: NO_PREFIX, defaultVersion: VERSIONS });",
        )],
    );
    let versioning = detect(&project, &files(&project), &consts, true)
        .versioning
        .unwrap();
    assert_eq!(versioning.default_versions, [Some("1".to_string()), None]);
    assert_eq!(versioning.prefix, "");

    let header = temp_root("versioning-header");
    let project = project_from(
        &header,
        &[(
            "src/main.ts",
            "app.enableVersioning({ type: VersioningType.HEADER, header: 'X-Version' });",
        )],
    );
    assert!(
        detect(&project, &files(&project), &header, true)
            .versioning
            .is_none()
    );

    let through_variable = temp_root("versioning-variable");
    let project = project_from(
        &through_variable,
        &[(
            "src/main.ts",
            "const uri = { type: VersioningType.URI as const, prefix: 'ver' } as const satisfies VersioningOptions;\n\
             app.enableVersioning(uri);",
        )],
    );
    let detected = detect(&project, &files(&project), &through_variable, true);
    assert_eq!(
        detected.versioning.map(|v| v.prefix).as_deref(),
        Some("ver")
    );
    let unreadable = temp_root("versioning-unreadable");
    let project = project_from(
        &unreadable,
        &[(
            "src/main.ts",
            "const header = { type: VersioningType.HEADER, header: 'X-Version' };\n\
             app.enableVersioning(header);",
        )],
    );
    assert!(
        detect(&project, &files(&project), &unreadable, true)
            .versioning
            .is_none()
    );
    let project = project_from(
        &unreadable,
        &[("src/main.ts", "function f(o) { app.enableVersioning(o); }")],
    );
    assert!(
        detect(&project, &files(&project), &unreadable, true)
            .versioning
            .is_none()
    );
}

#[test]
fn the_first_versioning_call_decides_and_imported_options_use_their_module() {
    let root = temp_root("versioning-first");
    let project = project_from(
        &root,
        &[
            (
                "src/main.ts",
                "app.enableVersioning({ type: VersioningType.HEADER, header: 'X-V' });",
            ),
            ("src/other.ts", "app.enableVersioning();"),
        ],
    );
    assert!(
        detect(&project, &files(&project), &root, true)
            .versioning
            .is_none()
    );

    let imported = temp_root("versioning-imported");
    let project = project_from(
        &imported,
        &[
            (
                "src/versioning.ts",
                "const PREFIX = 'ver';\nconst DEFAULT = '3';\n\
                 export const options = { type: VersioningType.URI, prefix: PREFIX, defaultVersion: DEFAULT };",
            ),
            (
                "src/main.ts",
                "import { options } from './versioning';\napp.enableVersioning(options);",
            ),
        ],
    );
    let versioning = detect(&project, &files(&project), &imported, true)
        .versioning
        .expect("URI versioning");
    assert_eq!(versioning.prefix, "ver");
    assert_eq!(versioning.default_versions, [Some("3".to_string())]);
}

#[test]
fn prefix_options_held_in_a_constant() {
    let root = temp_root("prefix-options");
    let project = project_from(
        &root,
        &[(
            "src/main.ts",
            "const options = { exclude: ['health'] } as const;\napp.setGlobalPrefix('api', options);",
        )],
    );
    let bootstrap = detect(&project, &files(&project), &root, true);
    assert!(bootstrap.excludes("get", "/health"));
    assert!(!bootstrap.excludes("get", "/other"));
}

#[test]
fn unreadable_options_never_widen_or_guess() {
    crate::diag::take_warnings();
    let root = temp_root("unreadable-options");
    let project = project_from(
        &root,
        &[(
            "src/main.ts",
            "app.setGlobalPrefix('api', { exclude: [{ path: 'health', method: METHOD }, 'ping', 'items/:id', DYNAMIC] });\n\
             app.enableVersioning({ prefix: getPrefix() });",
        )],
    );
    let bootstrap = detect(&project, &files(&project), &root, true);
    assert!(!bootstrap.excludes("post", "/health"));
    assert!(bootstrap.excludes("post", "/ping"));
    assert!(bootstrap.excludes("get", "/items/:itemId?"));
    assert!(bootstrap.versioning.is_none());
    assert_eq!(
        crate::diag::take_warnings(),
        [
            "cannot evaluate enableVersioning's options; paths are left unversioned",
            "cannot evaluate an entry of setGlobalPrefix's exclude; its route keeps the prefix",
            "cannot evaluate an entry of setGlobalPrefix's exclude; its route keeps the prefix"
        ]
    );
}

#[test]
fn an_unreadable_prefix_in_main_ts_is_not_replaced() {
    crate::diag::take_warnings();
    let root = temp_root("prefix-unreadable");
    let project = project_from(
        &root,
        &[
            ("src/main.ts", "app.setGlobalPrefix(getPrefix());"),
            ("src/other.ts", "app.setGlobalPrefix('other');"),
        ],
    );
    assert_eq!(detect(&project, &files(&project), &root, true).prefix, None);
    assert_eq!(crate::diag::take_warnings().len(), 1);
}

#[test]
fn an_exclude_array_held_in_a_constant() {
    let root = temp_root("exclude-const");
    let project = project_from(
        &root,
        &[
            (
                "src/excludes.ts",
                "const HEALTH = 'health';\nexport const EXCLUDES = [HEALTH];",
            ),
            (
                "src/main.ts",
                "import { EXCLUDES } from './excludes';\nconst BASE = { exclude: EXCLUDES };\n\
                 const OPTIONS = BASE;\napp.setGlobalPrefix('api', OPTIONS);",
            ),
        ],
    );
    assert!(detect(&project, &files(&project), &root, true).excludes("get", "/health"));
}

#[test]
fn without_prefix_detection_nothing_about_the_prefix_is_reported() {
    crate::diag::take_warnings();
    let root = temp_root("prefix-off");
    let project = project_from(
        &root,
        &[(
            "src/main.ts",
            "app.setGlobalPrefix(getPrefix());\napp.enableVersioning();",
        )],
    );
    let bootstrap = detect(&project, &files(&project), &root, false);
    assert_eq!(bootstrap.prefix, None);
    assert!(bootstrap.versioning.is_some());
    assert_eq!(crate::diag::take_warnings(), Vec::<String>::new());
}

#[test]
fn imported_prefixes_and_unreadable_versioning() {
    crate::diag::take_warnings();
    let root = temp_root("prefix-imported");
    let project = project_from(
        &root,
        &[
            (
                "src/prefix.ts",
                "const BASE = 'api';\nexport const PREFIX = `${BASE}/v2`;",
            ),
            (
                "src/main.ts",
                "import { PREFIX } from './prefix';\napp.setGlobalPrefix(PREFIX);\n\
                 app.enableVersioning({ type: VERSIONING_TYPE });",
            ),
        ],
    );
    let bootstrap = detect(&project, &files(&project), &root, true);
    assert_eq!(bootstrap.prefix.as_deref(), Some("api/v2"));
    assert!(bootstrap.versioning.is_none());
    assert_eq!(
        crate::diag::take_warnings(),
        ["cannot evaluate enableVersioning's options; paths are left unversioned"]
    );
}
