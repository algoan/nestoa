//! Property tests over generated NestJS projects: invariants every document
//! must hold, whatever its DTOs and routes.

use super::*;
use proptest::prelude::*;
use serde_json::Value;

/// A DTO property type; an index names one of the project's DTO classes.
#[derive(Debug, Clone)]
enum Ty {
    Keyword(&'static str),
    Ref(usize),
    RefArray(usize),
    NullableRef(usize),
    Partial(usize),
    Pick(usize),
}

impl Ty {
    fn ts(&self) -> String {
        match self {
            Ty::Keyword(ts) => ts.to_string(),
            Ty::Ref(i) => format!("Book{i}"),
            Ty::RefArray(i) => format!("Book{i}[]"),
            Ty::NullableRef(i) => format!("Book{i} | null"),
            Ty::Partial(i) => format!("Partial<Book{i}>"),
            Ty::Pick(i) => format!("Pick<Book{i}, 'title'>"),
        }
    }
}

fn ty(classes: usize) -> impl Strategy<Value = Ty> {
    let keyword = prop::sample::select(vec![
        "string",
        "number",
        "boolean",
        "Date",
        "string[]",
        "'draft' | 'published'",
        "Genre",
        "Record<string, number>",
        "[string, number]",
        "string | null",
    ]);
    prop_oneof![
        2 => keyword.prop_map(Ty::Keyword),
        1 => (0..classes).prop_map(Ty::Ref),
        1 => (0..classes).prop_map(Ty::RefArray),
        1 => (0..classes).prop_map(Ty::NullableRef),
        1 => (0..classes).prop_map(Ty::Partial),
        1 => (0..classes).prop_map(Ty::Pick),
    ]
}

/// A path segment: a literal, or a parameter that may be optional.
#[derive(Debug, Clone)]
enum Segment {
    Literal(String),
    Param { optional: bool },
}

#[derive(Debug, Clone)]
struct RouteSpec {
    verb: &'static str,
    segments: Vec<Segment>,
    returns: usize,
    array: bool,
    body: Option<usize>,
}

#[derive(Debug, Clone)]
struct ProjectSpec {
    /// Each DTO's properties beside `title`, as `(type, optional)`.
    classes: Vec<Vec<(Ty, bool)>>,
    routes: Vec<RouteSpec>,
}

fn project() -> impl Strategy<Value = ProjectSpec> {
    (1usize..5).prop_flat_map(|n| {
        let class = prop::collection::vec((ty(n), any::<bool>()), 0..5);
        let segment = prop_oneof![
            "[a-z]{1,5}".prop_map(Segment::Literal),
            any::<bool>().prop_map(|optional| Segment::Param { optional }),
        ];
        let verb = prop::sample::select(vec!["Get", "Post", "Put", "Delete", "Patch"]);
        let route = (
            verb,
            prop::collection::vec(segment, 0..4),
            0..n,
            any::<bool>(),
            prop::option::of(0..n),
        )
            .prop_map(|(verb, segments, returns, array, body)| RouteSpec {
                verb,
                segments,
                returns,
                array,
                body,
            });
        let classes = prop::collection::vec(class, n);
        (classes, prop::collection::vec(route, 1..5))
            .prop_map(|(classes, routes)| ProjectSpec { classes, routes })
    })
}

/// The project's `dto.ts` and `books.controller.ts`.
fn render(spec: &ProjectSpec) -> (String, String) {
    let mut dto = String::from("export enum Genre { Fiction = 'fiction', Poetry = 'poetry' }\n");
    for (i, props) in spec.classes.iter().enumerate() {
        dto.push_str(&format!("export class Book{i} {{\n  title: string;\n"));
        for (j, (ty, optional)) in props.iter().enumerate() {
            let mark = if *optional { "?" } else { "" };
            dto.push_str(&format!("  f{j}{mark}: {};\n", ty.ts()));
        }
        dto.push_str("}\n");
    }
    let classes: Vec<String> = (0..spec.classes.len())
        .map(|i| format!("Book{i}"))
        .collect();
    let mut ctrl = format!(
        "import {{ Body, Controller, Delete, Get, Param, Patch, Post, Put }} from '@nestjs/common';\n\
         import {{ {} }} from './dto';\n\n\
         @Controller('books')\nexport class BooksController {{\n",
        classes.join(", ")
    );
    for (r, route) in spec.routes.iter().enumerate() {
        // A literal first segment keeps two routes from sharing a path.
        let mut path = format!("r{r}");
        let mut params = Vec::new();
        // Two optional parameters with no literal between them expand to
        // unreachable paths (#138): only the first one stays optional.
        let mut after_optional = false;
        for (s, segment) in route.segments.iter().enumerate() {
            match segment {
                Segment::Literal(literal) => {
                    path.push_str(&format!("/{literal}"));
                    after_optional = false;
                }
                Segment::Param { optional } => {
                    let optional = *optional && !after_optional;
                    after_optional |= optional;
                    path.push_str(&format!("/:p{s}{}", if optional { "?" } else { "" }));
                    params.push(format!("@Param('p{s}') p{s}: string"));
                }
            }
        }
        if let Some(body) = route.body {
            params.push(format!("@Body() body: Book{body}"));
        }
        let returns = format!(
            "Book{}{}",
            route.returns,
            if route.array { "[]" } else { "" }
        );
        ctrl.push_str(&format!(
            "  @{}('{path}')\n  m{r}({}): Promise<{returns}> {{\n    return null as any;\n  }}\n",
            route.verb,
            params.join(", ")
        ));
    }
    ctrl.push_str("}\n");
    (dto, ctrl)
}

fn document(dto: &str, ctrl: &str) -> Value {
    let files = [("dto.ts", dto), ("books.controller.ts", ctrl)];
    let config = crate::config::Config::default();
    let entries = ["books.controller.ts"];
    let (routes, components) = extract_with("generated", &files, &entries, config.clone());
    to_openapi(&config, &routes, components)
}

/// Every `$ref` in `v`.
fn refs<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::Object(m) => {
            if let Some(Value::String(r)) = m.get("$ref") {
                out.push(r);
            }
            m.values().for_each(|v| refs(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| refs(v, out)),
        _ => {}
    }
}

/// The names of a path's templated parameters, sorted.
fn templated(path: &str) -> Vec<&str> {
    let mut names: Vec<&str> = path
        .split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
        .collect();
    names.sort_unstable();
    names
}

proptest! {
    /// A project of supported shapes gives a complete, deterministic
    /// document, valid once downgraded to 3.0.3 too.
    #[test]
    fn generated_projects_give_sound_documents(spec in project()) {
        let (dto, ctrl) = render(&spec);
        crate::diag::take_warnings();
        let doc = document(&dto, &ctrl);
        let warnings = crate::diag::take_warnings();
        prop_assert!(warnings.is_empty(), "{:?}\n{}\n{}", warnings, dto, ctrl);
        prop_assert!(crate::diag::unresolved(&doc).is_empty(), "{}\n{}", dto, ctrl);

        let mut found = Vec::new();
        refs(&doc, &mut found);
        for r in found {
            let name = r.strip_prefix("#/components/schemas/").unwrap_or(r);
            prop_assert!(doc["components"]["schemas"].get(name).is_some(), "dangling {}\n{}", r, dto);
        }

        // Each route keeps its operation, under its own `/books/r<n>` prefix.
        let paths = doc["paths"].as_object().unwrap();
        for (r, route) in spec.routes.iter().enumerate() {
            let prefix = format!("/books/r{r}");
            let verb = route.verb.to_lowercase();
            let documented = paths.iter().any(|(path, item)| {
                (*path == prefix || path.starts_with(&format!("{prefix}/")))
                    && item.get(&verb).is_some()
            });
            prop_assert!(documented, "no {} {}\n{}", verb, prefix, ctrl);
        }

        for (path, item) in paths {
            for (verb, op) in item.as_object().unwrap() {
                let mut declared: Vec<&str> = op["parameters"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["in"] == "path")
                    .filter_map(|p| p["name"].as_str())
                    .collect();
                declared.sort_unstable();
                prop_assert_eq!(templated(path), declared, "{} {}", verb, path);
            }
        }

        // Compared as text: `Value` equality ignores the order of object keys.
        let again = serde_json::to_string(&document(&dto, &ctrl)).unwrap();
        prop_assert_eq!(again, serde_json::to_string(&doc).unwrap(), "two runs differ");

        let mut v30 = doc.clone();
        crate::dialect::downgrade_to_30(&mut v30);
        let mut left = Vec::new();
        crate::dialect::tests::properties::leftovers(&v30, "", &mut left);
        prop_assert!(left.is_empty(), "{}\n{}", left.join("\n"), dto);
    }
}
