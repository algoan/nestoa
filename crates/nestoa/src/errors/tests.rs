//! Tests of automatic error-response generation.

use super::*;

fn signals<'a>(path: &'a str) -> RouteSignals<'a> {
    RouteSignals {
        auth_active: false,
        auth_opted_out: false,
        has_roles: false,
        has_body: false,
        pipes: &[],
        throws: &[],
        scanned_throws: &[],
        method: "get",
        path,
    }
}

#[test]
fn route_override_method_filter() {
    let mut cfg = ErrorResponses::default();
    cfg.routes.push(RouteErrors {
        when_path_ends_with: Some("/owners".into()),
        path: None,
        method: Some("post".into()),
        add: vec![422],
    });
    let post = RouteSignals {
        method: "post",
        ..signals("/v2/owners")
    };
    let get = RouteSignals {
        method: "get",
        ..signals("/v2/owners")
    };
    assert!(compute(&post, &cfg).contains_key(&422));
    assert!(!compute(&get, &cfg).contains_key(&422)); // GET sibling untouched
}

#[test]
fn scanned_throws_add_codes_and_respect_toggle() {
    let scanned = [422u16, 404u16];
    let sig = RouteSignals {
        scanned_throws: &scanned,
        ..signals("/x/{id}/reviews")
    };
    let on = compute(&sig, &ErrorResponses::default());
    assert_eq!(on[&422], "Unprocessable Entity");
    assert!(on.contains_key(&404));
    // Toggle off.
    let cfg = ErrorResponses {
        scan_throws: false,
        ..ErrorResponses::default()
    };
    assert!(compute(&sig, &cfg).is_empty());
}

#[test]
fn tier_a_auth_role_validation_and_pipes() {
    let cfg = ErrorResponses::default();
    let pipes = vec!["ParseObjectIdPipe".to_string()];
    let sig = RouteSignals {
        auth_active: true,
        has_roles: true,
        has_body: true,
        pipes: &pipes,
        ..signals("/v2/owners/{id}")
    };
    let errors = compute(&sig, &cfg);
    assert_eq!(
        errors.keys().copied().collect::<Vec<_>>(),
        vec![400, 401, 403, 404]
    );
    assert_eq!(errors[&404], "Not Found"); // ParseObjectIdPipe -> 404, not 400
    assert_eq!(errors[&400], "Validation failed");
}

#[test]
fn opt_out_suppresses_401() {
    let cfg = ErrorResponses::default();
    let sig = RouteSignals {
        auth_active: true,
        auth_opted_out: true,
        ..signals("/health")
    };
    assert!(compute(&sig, &cfg).is_empty());
}

#[test]
fn no_auth_when_scope_inactive() {
    let cfg = ErrorResponses::default();
    // auth_active is false regardless of scope; nothing else present.
    assert!(compute(&signals("/public"), &cfg).is_empty());
}

#[test]
fn enum_pipe_maps_to_400() {
    let cfg = ErrorResponses::default();
    let pipes = vec!["ParseEnumPipe".to_string()];
    let sig = RouteSignals {
        pipes: &pipes,
        ..signals("/x/{name}")
    };
    assert_eq!(
        compute(&sig, &cfg).keys().copied().collect::<Vec<_>>(),
        vec![400]
    );
}

#[test]
fn throws_and_route_overrides_add_tier_b() {
    let mut cfg = ErrorResponses::default();
    cfg.routes.push(RouteErrors {
        when_path_ends_with: Some("/publish".into()),
        path: None,
        method: None,
        add: vec![409],
    });
    let throws = vec![(422u16, Some("author disabled".to_string()))];
    let sig = RouteSignals {
        throws: &throws,
        ..signals("/library/publish")
    };
    let errors = compute(&sig, &cfg);
    assert_eq!(errors[&422], "author disabled");
    assert_eq!(errors[&409], "Conflict");
}

#[test]
fn global_error_gated_on_suffix() {
    let mut cfg = ErrorResponses::default();
    cfg.global.push(GlobalError {
        status: 413,
        when_path_ends_with: Some("/logo".into()),
        description: None,
    });
    let hit = RouteSignals {
        has_body: true,
        ..signals("/orgs/{id}/logo")
    };
    let miss = RouteSignals {
        has_body: true,
        ..signals("/orgs/{id}")
    };
    assert!(compute(&hit, &cfg).contains_key(&413));
    assert!(!compute(&miss, &cfg).contains_key(&413));
}

#[test]
fn disabled_emits_nothing() {
    let cfg = ErrorResponses {
        enabled: false,
        ..ErrorResponses::default()
    };
    let sig = RouteSignals {
        auth_active: true,
        has_roles: true,
        ..signals("/x")
    };
    assert!(compute(&sig, &cfg).is_empty());
}

#[test]
fn validation_can_be_turned_off() {
    let cfg = ErrorResponses {
        validation: false,
        ..ErrorResponses::default()
    };
    let sig = RouteSignals {
        has_body: true,
        ..signals("/x")
    };
    assert!(compute(&sig, &cfg).is_empty());
}

#[test]
fn configured_paths_accept_express_params() {
    let ro = RouteErrors {
        when_path_ends_with: None,
        path: Some("/v2/owners/:id".into()),
        method: None,
        add: vec![409],
    };
    assert!(route_matches(&ro, "get", "/v2/owners/{id}"));
    let suffix = RouteErrors {
        when_path_ends_with: Some(":id/publish".into()),
        path: None,
        ..ro
    };
    assert!(route_matches(&suffix, "post", "/v2/owners/{id}/publish"));
    let in_segment = RouteErrors {
        when_path_ends_with: None,
        path: Some("/files/:name.:ext".into()),
        ..suffix
    };
    assert!(route_matches(&in_segment, "get", "/files/{name}.{ext}"));
}

#[test]
fn rules_that_match_no_route_warn() {
    crate::diag::take_warnings();
    let cfg = ErrorResponses {
        global: vec![GlobalError {
            status: 413,
            when_path_ends_with: Some("/logo".into()),
            description: None,
        }],
        routes: vec![
            RouteErrors {
                when_path_ends_with: None,
                path: Some("/owners".into()),
                method: Some("post".into()),
                add: vec![409],
            },
            RouteErrors {
                when_path_ends_with: None,
                path: Some("/v2/owners".into()),
                method: Some("post".into()),
                add: vec![409],
            },
        ],
        ..ErrorResponses::default()
    };
    let routes = [("post", "/v2/owners"), ("get", "/v2/owners")];
    warn_unmatched(&cfg, routes.iter().copied());
    let warnings = crate::diag::take_warnings();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("413"), "{warnings:?}");
    assert!(warnings[1].contains("\"/owners\""), "{warnings:?}");
}
