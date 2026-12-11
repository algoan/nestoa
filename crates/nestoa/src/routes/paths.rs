//! Joining, expanding and converting Express paths to OpenAPI paths.

use std::path::Path;

use indexmap::IndexMap;
use serde_json::{Value, json};
use swc_ecma_ast::{Expr, Lit, PropName};

use super::{ParamLocation, RouteParam};

/// The handler's parameters as they apply to one concrete `path`. A handler
/// serving several paths (`@Get([':id', 'all'])`) declares the union of their
/// parameters, so a path parameter absent from this path is dropped; a
/// templated segment the handler never binds (e.g. read through a whole-object
/// `@Param()`) is declared as a plain string, since OpenAPI requires every
/// template to have one.
pub(super) fn params_for_path(params: &[RouteParam], path: &str) -> Vec<RouteParam> {
    let templated: Vec<&str> = path
        .split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
        .collect();
    let mut out: Vec<RouteParam> = params
        .iter()
        .filter(|p| p.location != ParamLocation::Path || templated.contains(&p.name.as_str()))
        .cloned()
        .collect();
    for name in templated {
        if !out
            .iter()
            .any(|p| p.location == ParamLocation::Path && p.name == name)
        {
            out.push(RouteParam {
                name: name.to_string(),
                location: ParamLocation::Path,
                required: true,
                schema: json!({ "type": "string" }),
                description: None,
            });
        }
    }
    out
}

/// The name an anonymous `export default class` controller goes by, from its
/// file: `items.controller.ts` gives `ItemsController`.
pub(super) fn anonymous_class_name(file: &Path) -> String {
    let stem = file
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.split('.').next())
        .unwrap_or("Default");
    let pascal: String = stem
        .split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars
                .next()
                .map(|c| c.to_ascii_uppercase().to_string() + chars.as_str())
                .unwrap_or_default()
        })
        .collect();
    format!("{pascal}Controller")
}

pub(crate) fn strip_suffix_ci<'a>(s: &'a str, suffix: &str) -> &'a str {
    if s.len() >= suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix) {
        &s[..s.len() - suffix.len()]
    } else {
        s
    }
}

/// The Express-style route path a prefix, controller path and method path
/// join into.
pub(super) fn join_paths(prefix: Option<&str>, base: &str, sub: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(p) = prefix {
        out.push_str(&normalize_segment(p));
    }
    out.push_str(&normalize_segment(base));
    if let Some(s) = sub {
        out.push_str(&normalize_segment(s));
    }
    out
}

/// One OpenAPI path an Express route path stands for, with the `pattern` of
/// each constrained parameter.
#[derive(Clone, PartialEq)]
pub(super) struct ConcretePath {
    pub(super) path: String,
    pub(super) patterns: Vec<(String, String)>,
}

/// The OpenAPI paths an Express route path matches. An optional parameter
/// (`:id?`, or Express 5's `{/:id}`) gives the path with and without it, and
/// a constraint (`:id(\\d+)`) becomes the parameter's `pattern`.
pub(super) fn concrete_paths(express: &str) -> Vec<ConcretePath> {
    expand_groups(express)
        .iter()
        .flat_map(|p| expand_optional_params(p))
        .map(|(path, patterns)| {
            // Joining `/users` and `{/:id}` leaves `/users//:id` once expanded.
            let mut path = path;
            while path.contains("//") {
                path = path.replace("//", "/");
            }
            ConcretePath {
                path: if path.is_empty() {
                    "/".to_string()
                } else {
                    openapi_params(&path)
                },
                patterns,
            }
        })
        .fold(Vec::new(), |mut out, p| {
            if !out.contains(&p) {
                out.push(p);
            }
            out
        })
}

/// Express 5 optional groups: `/users{/:id}` is `/users/:id` and `/users`.
fn expand_groups(path: &str) -> Vec<String> {
    let Some((open, close)) = optional_group(path) else {
        return vec![path.to_string()];
    };
    let (head, inner) = (&path[..open], &path[open + 1..close]);
    expand_groups(&path[close + 1..])
        .into_iter()
        .flat_map(|rest| [format!("{head}{inner}{rest}"), format!("{head}{rest}")])
        .collect()
}

/// The byte positions of the first `{` and its `}` that delimit an optional
/// group: braces inside a parameter's `(regex)`, or escaped, are part of it.
fn optional_group(path: &str) -> Option<(usize, usize)> {
    let (mut depth, mut escaped, mut open) = (0usize, false, None);
    for (i, c) in path.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '{' if depth == 0 && open.is_none() => open = Some(i),
            '}' if depth == 0 => {
                if let Some(open) = open {
                    return Some((open, i));
                }
            }
            _ => {}
        }
    }
    None
}

/// Express 4 parameters: `:id?` is optional, `:id(\\d+)` constrained. Every
/// variant has plain `:name` parameters, paired with the patterns it binds.
fn expand_optional_params(path: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut variants: Vec<(String, Vec<(String, String)>)> = vec![(String::new(), Vec::new())];
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        if c != ':' {
            for (p, _) in &mut variants {
                p.push(c);
            }
            continue;
        }
        let mut name = String::new();
        while let Some(&next) = chars.peek()
            && (next.is_ascii_alphanumeric() || next == '_')
        {
            name.push(next);
            chars.next();
        }
        let mut pattern = None;
        if chars.peek() == Some(&'(') {
            chars.next();
            let (mut regex, mut depth, mut escaped) = (String::new(), 1, false);
            for next in chars.by_ref() {
                match next {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                if depth == 0 {
                    break;
                }
                regex.push(next);
            }
            pattern = Some(format!("^(?:{regex})$"));
        }
        let optional = chars.peek() == Some(&'?') && chars.next().is_some();
        let mut with: Vec<_> = variants.clone();
        for (p, patterns) in &mut with {
            p.push(':');
            p.push_str(&name);
            if let Some(pattern) = &pattern {
                patterns.push((name.clone(), pattern.clone()));
            }
        }
        if optional {
            // The separator before an omitted parameter goes with it:
            // `/:id?` and `:file.:ext?`.
            for (p, _) in &mut variants {
                if p.ends_with(['/', '.']) {
                    p.pop();
                }
            }
            with.extend(variants);
        }
        variants = with;
    }
    variants
}

/// `params` with each constrained path parameter's `pattern` set.
pub(super) fn with_patterns(
    mut params: Vec<RouteParam>,
    patterns: &[(String, String)],
) -> Vec<RouteParam> {
    for p in &mut params {
        if p.location == ParamLocation::Path
            && let Some((_, pattern)) = patterns.iter().find(|(name, _)| *name == p.name)
            && p.schema.is_object()
        {
            // OpenAPI 3.0 ignores every sibling of a `$ref`.
            if p.schema.get("$ref").is_some() {
                p.schema = json!({ "allOf": [p.schema.take()] });
            }
            p.schema["pattern"] = Value::String(pattern.clone());
        }
    }
    params
}

/// Convert Express-style `:param` placeholders to OpenAPI `{param}`, wherever
/// they appear in a segment (`/files/:name.:ext` → `/files/{name}.{ext}`).
pub(crate) fn openapi_params(path: &str) -> String {
    let mut formatted = String::with_capacity(path.len());
    let mut chars = path.chars().peekable();
    while let Some(c) = chars.next() {
        if c == ':' {
            let mut name = String::new();
            while let Some(&next) = chars.peek() {
                if next.is_ascii_alphanumeric() || next == '_' {
                    name.push(next);
                    chars.next();
                } else {
                    break;
                }
            }
            formatted.push('{');
            formatted.push_str(&name);
            formatted.push('}');
        } else {
            formatted.push(c);
        }
    }
    formatted
}

/// Whether an OpenAPI path matches a `@route-mapping` key. The key names a
/// trailing portion of the path (usually the last segment, e.g. `chapters`, but
/// possibly several, e.g. `chapters/start`); it matches when the path equals it
/// or ends with `/<suffix>`. Leading/trailing slashes on the key are ignored.
pub(super) fn path_matches_suffix(path: &str, suffix: &str) -> bool {
    let suffix = suffix.trim_matches('/');
    if suffix.is_empty() {
        return false;
    }
    let path = path.trim_end_matches('/');
    path == suffix || path.ends_with(&format!("/{suffix}"))
}

/// Warn about paths that differ only in their parameter names
/// (`/users/{id}` and `/users/{slug}`): OpenAPI forbids them, as the router
/// can't tell them apart either.
pub(super) fn warn_param_name_conflicts<'a>(paths: impl Iterator<Item = &'a String>) {
    let mut by_template: IndexMap<String, Vec<&str>> = IndexMap::new();
    for path in paths {
        let mut template = String::with_capacity(path.len());
        let mut in_param = false;
        for c in path.chars() {
            match c {
                '{' => in_param = true,
                '}' => {
                    in_param = false;
                    template.push_str("{}");
                }
                _ if !in_param => template.push(c),
                _ => {}
            }
        }
        by_template.entry(template).or_default().push(path);
    }
    for mut group in by_template.into_values().filter(|g| g.len() > 1) {
        group.sort_unstable();
        crate::diag::warn(format!(
            "paths {} differ only in parameter names, which OpenAPI forbids",
            group.join(" and ")
        ));
    }
}

/// A property's static name, numbers spelled as JavaScript keys them; a
/// computed key counts when it is a literal (`['list']`, `[1]`). Empty
/// otherwise.
pub(crate) fn prop_name_text(key: &PropName) -> String {
    match key {
        PropName::Ident(i) => i.sym.to_string(),
        PropName::Str(s) => s.value.to_string_lossy().into_owned(),
        PropName::Num(n) => n.value.to_string(),
        PropName::Computed(c) => match crate::constval::unwrap(&c.expr) {
            Expr::Lit(Lit::Str(s)) => s.value.to_string_lossy().into_owned(),
            Expr::Lit(Lit::Num(n)) => n.value.to_string(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

pub(super) fn normalize_segment(s: &str) -> String {
    let s = s.trim().trim_matches('/');
    if s.is_empty() {
        "".to_string()
    } else {
        format!("/{}", s)
    }
}
