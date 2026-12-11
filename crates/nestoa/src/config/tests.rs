//! Tests of config loading, defaults and deserialisation.

use super::*;

#[test]
fn asyncapi_is_off_by_default_and_defaults_its_publishers() {
    assert!(Config::default().asyncapi.is_none());
    let cfg: Config = serde_json::from_str(r#"{ "asyncapi": {} }"#).unwrap();
    let asyncapi = cfg.asyncapi.expect("an empty section enables it");
    assert_eq!(asyncapi.output, PathBuf::from("asyncapi.json"));
    assert_eq!(asyncapi.output_format(), OutputFormat::Json);
    let methods: Vec<&str> = asyncapi
        .publishers
        .iter()
        .map(|p| p.method.as_str())
        .collect();
    assert_eq!(methods, ["emit", "send"]);
    assert!(
        asyncapi.publishers[0]
            .receiver_types
            .contains(&"ClientProxy".to_string())
    );

    let cfg: Config = serde_json::from_str(
        r#"{ "asyncapi": { "output": "events.yaml", "publishers": [
            { "method": "publish", "payloadProperty": "data", "typeArgument": 0 }
        ] } }"#,
    )
    .unwrap();
    let asyncapi = cfg.asyncapi.unwrap();
    assert_eq!(asyncapi.output_format(), OutputFormat::Yaml);
    assert_eq!(
        asyncapi.publishers,
        [Publisher {
            method: "publish".into(),
            receiver_types: Vec::new(),
            channel: 0,
            payload: 1,
            payload_property: Some("data".into()),
            type_argument: Some(0),
        }]
    );
    assert!(serde_json::from_str::<Config>(r#"{ "asyncapi": { "channels": {} } }"#).is_err());
}

#[test]
fn parses_interceptors_config() {
    let cfg: Config = serde_json::from_str(
        r#"{ "interceptors": {
            "LoggingInterceptor": { "ignore": true },
            "MultiStatusInterceptor": { "requestBody": "single-or-array" }
        } }"#,
    )
    .expect("valid interceptors config parses");
    assert!(cfg.interceptors["LoggingInterceptor"].ignore);
    assert_eq!(
        cfg.interceptors["MultiStatusInterceptor"].request_body,
        Some(RequestBodyTransform::SingleOrArray)
    );
}

#[test]
fn parses_decorator_aliases_of_both_forms() {
    let cfg: Config = serde_json::from_str(
        r#"{ "decoratorAliases": {
            "CurrentUser": "user",
            "Paginate": { "query": {
                "limit": { "schema": { "type": "integer" }, "nameFrom": "perPageName" }
            } }
        } }"#,
    )
    .expect("valid decoratorAliases parse");
    assert_eq!(
        cfg.decorator_aliases["CurrentUser"],
        DecoratorAlias::Kind(DecoratorAliasKind::User)
    );
    let DecoratorAlias::Reads(reads) = &cfg.decorator_aliases["Paginate"] else {
        panic!("expected the object form");
    };
    let limit = &reads.query["limit"];
    assert_eq!(limit.name_from.as_deref(), Some("perPageName"));
    assert!(!limit.required);
    for bad in [
        r#""cookie""#,
        r#"{ "header": {} }"#,
        r#"{ "query": { "page": { "type": "integer" } } }"#,
        r#"{ "query": { "page": { "schema": "integer" } } }"#,
        r#"{ "query": { "page": { "schema": null } } }"#,
    ] {
        let json = format!(r#"{{ "decoratorAliases": {{ "Paginate": {bad} }} }}"#);
        assert!(serde_json::from_str::<Config>(&json).is_err(), "{bad}");
    }
}

#[test]
fn parses_response_override() {
    let cfg: Config = serde_json::from_str(
        r#"{ "interceptors": {
            "SigningInterceptor": {
                "response": {
                    "whenPathEndsWith": "/signed",
                    "schema": { "type": "object", "properties": { "signature": { "type": "string" } } }
                }
            }
        } }"#,
    )
    .expect("valid response override config parses");
    let ov = cfg.interceptors["SigningInterceptor"]
        .response
        .as_ref()
        .expect("response override present");
    assert_eq!(ov.when_path_ends_with.as_deref(), Some("/signed"));
    assert_eq!(ov.schema["type"], "object");
}

#[test]
fn merge_value_overrides_scalars_and_merges_objects() {
    let mut base = serde_json::json!({
        "output": "openapi.yaml",
        "resolvePackages": ["@acme/*"],
        "info": { "title": "Base", "version": "1.0" }
    });
    merge_value(
        &mut base,
        serde_json::json!({ "info": { "title": "Child" } }),
    );
    assert_eq!(base["output"], "openapi.yaml");
    assert_eq!(base["resolvePackages"][0], "@acme/*");
    assert_eq!(base["info"]["title"], "Child"); // child overrides
    assert_eq!(base["info"]["version"], "1.0"); // sibling inherited
}

#[test]
fn merge_value_replaces_arrays_wholesale() {
    let mut base = serde_json::json!({ "include": ["src", "lib"] });
    merge_value(&mut base, serde_json::json!({ "include": ["app"] }));
    assert_eq!(base["include"], serde_json::json!(["app"]));
}

#[test]
fn extends_merges_base_config() {
    let dir = std::env::temp_dir().join(format!("nestoa-extends-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("services/svc")).unwrap();
    std::fs::write(
        dir.join("nestoa.base.json"),
        r#"{ "output": "openapi.yaml", "resolvePackages": ["@acme/*"] }"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("services/svc/nestoa.config.json"),
        r#"{ "extends": "../../nestoa.base.json", "info": { "title": "Svc", "version": "2.0" } }"#,
    )
    .unwrap();

    let cfg = Config::load(
        Some(&dir.join("services/svc/nestoa.config.json")),
        &dir.join("services/svc"),
    )
    .expect("config with extends loads");
    assert_eq!(cfg.info.title, "Svc"); // from child
    assert_eq!(cfg.info.version, "2.0"); // from child
    assert_eq!(cfg.resolve_packages, vec!["@acme/*".to_string()]); // from base
    assert_eq!(cfg.output, PathBuf::from("openapi.yaml")); // from base
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn extends_missing_target_errors() {
    let dir = std::env::temp_dir().join(format!("nestoa-extends-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("nestoa.config.json"),
        r#"{ "extends": "./does-not-exist.json" }"#,
    )
    .unwrap();
    let err = Config::load(Some(&dir.join("nestoa.config.json")), &dir);
    assert!(err.is_err(), "missing extends target should error");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn missing_explicit_config_errors() {
    let dir = std::env::temp_dir();
    let missing = dir.join(format!("nestoa-missing-{}.json", std::process::id()));
    let err = Config::load(Some(&missing), &dir).expect_err("a missing --config should error");
    assert!(format!("{err:#}").contains("not found"), "{err:#}");
}

#[test]
fn extends_cycle_errors() {
    let dir = std::env::temp_dir().join(format!("nestoa-extends-cycle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("nestoa.config.json"),
        r#"{ "extends": "./b.json" }"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("b.json"),
        r#"{ "extends": "./nestoa.config.json" }"#,
    )
    .unwrap();
    let err = Config::load(Some(&dir.join("nestoa.config.json")), &dir)
        .expect_err("an extends cycle should error");
    let msg = format!("{err:#}");
    assert!(msg.contains("\"extends\" cycle"), "{msg}");
    assert!(msg.contains("b.json -> "), "{msg}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn unknown_info_key_is_rejected() {
    let err = serde_json::from_str::<Config>(r#"{ "info": { "titel": "X" } }"#)
        .expect_err("a misspelt info key should error");
    assert!(err.to_string().contains("titel"), "{err}");
}

#[test]
fn error_responses_defaults_when_absent() {
    let cfg: Config = serde_json::from_str("{}").expect("empty config parses");
    let er = &cfg.error_responses;
    assert!(er.enabled);
    assert_eq!(er.auth, AuthScope::Global);
    assert_eq!(er.auth_opt_out, vec!["Unprotected".to_string()]);
    assert_eq!(er.role_decorators, vec!["Roles".to_string()]);
    assert!(er.validation);
    assert_eq!(er.pipes.get("ParseObjectIdPipe"), Some(&404));
    assert_eq!(er.pipes.get("ParseEnumPipe"), Some(&400));
}

#[test]
fn error_responses_partial_override_keeps_other_defaults() {
    let cfg: Config = serde_json::from_str(
        r#"{ "errorResponses": {
            "auth": "per-controller",
            "pipes": { "ParseObjectIdPipe": 400 },
            "routes": [ { "whenPathEndsWith": "/publish", "add": [409] } ],
            "global": [ { "status": 413, "whenPathEndsWith": "/logo" } ]
        } }"#,
    )
    .expect("partial errorResponses parses");
    let er = &cfg.error_responses;
    assert_eq!(er.auth, AuthScope::PerController);
    assert_eq!(er.pipes.get("ParseObjectIdPipe"), Some(&400)); // overridden
    assert!(er.validation); // default preserved
    assert_eq!(er.auth_opt_out, vec!["Unprotected".to_string()]); // default preserved
    assert_eq!(er.routes[0].add, vec![409]);
    assert_eq!(
        er.routes[0].when_path_ends_with.as_deref(),
        Some("/publish")
    );
    assert_eq!(er.global[0].status, 413);
}

#[test]
fn error_schema_is_a_type_name_or_a_schema_object() {
    let schema = |json: &str| {
        serde_json::from_str::<Config>(&format!(r#"{{ "errorResponses": {json} }}"#))
            .map(|c| c.error_responses.schema)
    };
    assert_eq!(schema("{}").unwrap(), None);
    assert_eq!(
        schema(r#"{ "schema": "HttpError" }"#).unwrap(),
        Some(ErrorSchema::Type("HttpError".into()))
    );
    let Some(ErrorSchema::Inline(inline)) =
        schema(r#"{ "schema": { "type": "object" } }"#).unwrap()
    else {
        panic!("an object is an inline schema");
    };
    assert_eq!(inline["type"], "object");
    for bad in ["42", "true", r#"["HttpError"]"#] {
        let err = schema(&format!(r#"{{ "schema": {bad} }}"#)).expect_err(bad);
        assert!(err.to_string().contains("`schema`"), "{err}");
    }
}

#[test]
fn rejects_unknown_interceptor_key() {
    let err = serde_json::from_str::<Config>(r#"{ "interceptors": { "X": { "bogus": true } } }"#);
    assert!(
        err.is_err(),
        "deny_unknown_fields should reject unknown keys"
    );
}
