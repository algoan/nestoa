//! Tests of `unify`, which binds an interceptor's type parameters.

use super::*;

#[test]
fn unify_binds_bare_param() {
    let (_p, dir, _) = build("unify1", &[]);
    let parser = ParsingContext::default();
    let params: HashSet<String> = ["T".to_string()].into_iter().collect();
    let pattern = parse_ty(&dir, &parser, "p", "T");
    let concrete = parse_ty(&dir, &parser, "c", "Project");
    let mut env = TypeEnv::new();
    assert!(unify(&params, &pattern, &concrete, &dir, &mut env));
    assert!(env.contains_key("T"));
}

#[test]
fn unify_binds_through_array_and_generic() {
    let (_p, dir, _) = build("unify2", &[]);
    let parser = ParsingContext::default();
    let params: HashSet<String> = ["T".to_string()].into_iter().collect();

    let mut env = TypeEnv::new();
    assert!(unify(
        &params,
        &parse_ty(&dir, &parser, "pa", "T[]"),
        &parse_ty(&dir, &parser, "ca", "Project[]"),
        &dir,
        &mut env,
    ));
    assert!(env.contains_key("T"));

    let mut env = TypeEnv::new();
    assert!(unify(
        &params,
        &parse_ty(&dir, &parser, "pg", "DataToPaginate<T>"),
        &parse_ty(&dir, &parser, "cg", "DataToPaginate<Project>"),
        &dir,
        &mut env,
    ));
    assert!(env.contains_key("T"));
}

#[test]
fn unify_rejects_mismatched_head_and_arity() {
    let (_p, dir, _) = build("unify3", &[]);
    let parser = ParsingContext::default();
    let params: HashSet<String> = ["T".to_string()].into_iter().collect();

    let mut env = TypeEnv::new();
    assert!(!unify(
        &params,
        &parse_ty(&dir, &parser, "ph", "DataToPaginate<T>"),
        &parse_ty(&dir, &parser, "ch", "Other<Project>"),
        &dir,
        &mut env,
    ));

    let mut env = TypeEnv::new();
    assert!(!unify(
        &params,
        &parse_ty(&dir, &parser, "pn", "Foo<T>"),
        &parse_ty(&dir, &parser, "cn", "Foo"),
        &dir,
        &mut env,
    ));
}
