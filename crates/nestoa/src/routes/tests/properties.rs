//! Property tests of path joining and expansion.

use super::*;
use crate::routes::paths::strip_suffix_ci;
use proptest::prelude::*;

/// One segment of an Express route path.
#[derive(Debug, Clone)]
enum Segment {
    Literal(String),
    /// `:name`, `:name?`, `:name(\d+)`, `:name(\d+)?`.
    Param {
        optional: bool,
        constrained: bool,
    },
    /// An Express 5 optional group, `{/:name}`.
    Group,
}

fn segment() -> impl Strategy<Value = Segment> {
    prop_oneof![
        3 => "[a-z][a-z0-9-]{0,5}".prop_map(Segment::Literal),
        2 => (any::<bool>(), any::<bool>())
            .prop_map(|(optional, constrained)| Segment::Param { optional, constrained }),
        1 => Just(Segment::Group),
    ]
}

/// An Express route path and its parameters, as `(name, optional)`, each
/// name unique.
fn express_path() -> impl Strategy<Value = (String, Vec<(String, bool)>)> {
    prop::collection::vec(segment(), 0..6).prop_map(|segments| {
        let mut path = String::new();
        let mut params: Vec<(String, bool)> = Vec::new();
        // Whether an optional parameter came since the last literal.
        let mut after_optional = false;
        for (i, segment) in segments.into_iter().enumerate() {
            let name = format!("p{i}");
            // Two optional parameters with no literal between them expand
            // to unreachable paths (#138): the second one is made required
            // until that is fixed.
            let (optional, constrained, group) = match segment {
                Segment::Literal(literal) => {
                    path.push_str(&format!("/{literal}"));
                    after_optional = false;
                    continue;
                }
                Segment::Param {
                    optional,
                    constrained,
                } => (optional && !after_optional, constrained, false),
                Segment::Group => (!after_optional, false, !after_optional),
            };
            if group {
                path.push_str(&format!("{{/:{name}}}"));
            } else {
                path.push_str(&format!("/:{name}"));
                if constrained {
                    path.push_str("(\\d+)");
                }
                if optional {
                    path.push('?');
                }
            }
            params.push((name, optional));
            after_optional |= optional;
        }
        (path, params)
    })
}

/// The parameter names templated in an OpenAPI path.
fn templated(path: &str) -> Vec<&str> {
    path.split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
        .collect()
}

/// An OpenAPI path with its parameter names blanked: two paths with the same
/// shape are the same route to OpenAPI.
fn shape(path: &str) -> String {
    let mut out = String::new();
    let mut in_param = false;
    for c in path.chars() {
        match c {
            '{' => in_param = true,
            '}' => {
                in_param = false;
                out.push_str("{}");
            }
            _ if !in_param => out.push(c),
            _ => {}
        }
    }
    out
}

proptest! {
    #[test]
    fn concrete_paths_never_panics(s in "[/:?(){}\\\\a-z.*+]{0,24}") {
        let _ = concrete_paths(&s);
    }

    /// The suffix is only stripped whole, and from ASCII names only until
    /// non-ASCII ones stop panicking (#136).
    #[test]
    fn strip_suffix_ci_strips_a_trailing_suffix(s in "[ -~]{0,12}", suffix in "[A-Za-z]{0,10}") {
        let stripped = strip_suffix_ci(&s, &suffix);
        prop_assert!(s.starts_with(stripped));
        if stripped.len() != s.len() {
            prop_assert!(s[stripped.len()..].eq_ignore_ascii_case(&suffix));
        }
    }

    /// A suffix in any casing is stripped.
    #[test]
    fn strip_suffix_ci_ignores_the_suffix_case(
        stem in "[ -~]{0,8}",
        suffix in "[A-Za-z]{1,10}",
        upper in prop::collection::vec(any::<bool>(), 10),
    ) {
        let cased: String = suffix
            .chars()
            .zip(&upper)
            .map(|(c, up)| if *up { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() })
            .collect();
        let name = format!("{stem}{cased}");
        prop_assert_eq!(strip_suffix_ci(&name, &suffix), stem.as_str());
    }

    /// Each optional parameter doubles the paths, a required one is in every
    /// path, and every path is a well-formed OpenAPI path.
    #[test]
    fn express_paths_expand_to_every_variant((express, params) in express_path()) {
        let optional = params.iter().filter(|(_, optional)| *optional).count();
        let paths: Vec<String> = concrete_paths(&express).into_iter().map(|p| p.path).collect();
        prop_assert_eq!(paths.len(), 1 << optional, "{} -> {:?}", express, paths);
        for path in &paths {
            prop_assert!(path.starts_with('/'), "{}", path);
            prop_assert!(!path.contains("//") && !path.contains(':'), "{}", path);
            prop_assert!(path == "/" || !path.ends_with('/'), "{} from {}", path, express);
            let names = templated(path);
            for name in &names {
                prop_assert!(params.iter().any(|(n, _)| n == name), "{} from {}", path, express);
            }
            for (name, _) in params.iter().filter(|(_, optional)| !optional) {
                prop_assert!(names.contains(&name.as_str()), "{} lacks {}", path, name);
            }
        }
        let mut shapes: Vec<String> = paths.iter().map(|p| shape(p)).collect();
        shapes.sort_unstable();
        shapes.dedup();
        prop_assert_eq!(shapes.len(), paths.len(), "ambiguous paths {:?}", paths);
    }

    #[test]
    fn joined_paths_expand_to_well_formed_paths(
        prefix in proptest::option::of("/?[a-z]{0,4}/?"),
        base in "/?[a-z]{0,4}(/[a-z]{1,4})?/?",
        (sub, _) in express_path(),
    ) {
        // A method path starting with an optional group leaves a trailing
        // slash when the group is omitted (#137).
        prop_assume!(!sub.starts_with('{'));
        let joined = join_paths(prefix.as_deref(), &base, Some(&sub));
        for p in concrete_paths(&joined) {
            prop_assert!(p.path.starts_with('/'), "{}", p.path);
            prop_assert!(!p.path.contains("//"), "{} from {}", p.path, joined);
            prop_assert!(p.path == "/" || !p.path.ends_with('/'), "{} from {}", p.path, joined);
        }
    }
}
