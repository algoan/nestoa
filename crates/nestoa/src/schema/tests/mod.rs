//! Tests of TypeScript type lowering to JSON Schema.

use super::*;
use crate::parse::ParsingContext;
use crate::symbols::Symbol;
use serde_json::json;

mod classes;
mod components;
mod declarations;
mod generic_defaults;
mod generics;
mod jsdoc;
mod keyof;
mod object_edits;
mod optionality;
mod properties;
mod tuples;
mod unions;
mod utility_types;

fn project_from(files: &[(&str, &str)]) -> (Project, std::path::PathBuf) {
    // Unique per call so tests running in parallel never share a dir.
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("nestoa-schema-{}-{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let parser = ParsingContext::default();
    let mut project = Project::default();
    for (rel, body) in files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        project.add(parser.parse_file(&path).unwrap());
    }
    (project, dir)
}

/// Lower each named declaration of `main.ts`, after writing `dto.ts` next to
/// it, and return the schemas in order.
fn lower_all(dto: &str, main: &str, names: &[&str]) -> Vec<Value> {
    lower_with(&[("dto.ts", dto)], main, names)
}

/// `lower_all` with any set of sibling files next to `main.ts`.
fn lower_with(files: &[(&str, &str)], main: &str, names: &[&str]) -> Vec<Value> {
    let mut all = files.to_vec();
    all.push(("main.ts", main));
    let (project, dir) = project_from(&all);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let main_file = dir.join("main.ts");
    names
        .iter()
        .map(|name| {
            let (decl_file, sym) = project.resolve(&main_file, name).expect(name);
            ctx.symbol_to_schema(&decl_file, &sym)
        })
        .collect()
}

fn prop_names(schema: &Value) -> Vec<&str> {
    schema["properties"]
        .as_object()
        .map(|p| p.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

fn required_names(schema: &Value) -> Vec<&str> {
    schema["required"]
        .as_array()
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn ref_name(schema: &Value, prop: &str) -> String {
    schema
        .get("properties")
        .and_then(|p| p.get(prop))
        .and_then(|p| p.get("$ref"))
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("expected $ref on property {prop}"))
        .strip_prefix("#/components/schemas/")
        .unwrap()
        .to_string()
}

/// Lower `name` from `dto.ts` with the interceptor env `T -> Bound`, the
/// way `interceptors.rs` does, returning the schema and the components.
fn lower_under_env(dto: &str, name: &str) -> (Value, IndexMap<String, Value>) {
    let (project, dir) = project_from(&[("dto.ts", dto)]);
    let file = dir.join("dto.ts");
    let mut env = TypeEnv::new();
    if let Some((_, Symbol::TypeAlias(bound))) = project.resolve(&file, "Bound") {
        env.insert(
            "T".to_string(),
            TypeBinding {
                origin_file: file.clone(),
                ty: (*bound.type_ann).clone(),
                resolved: None,
                admits_undefined: None,
                awaited_admits_undefined: None,
                scope: None,
            },
        );
    }
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: Some(env),
        inline_generics: true,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let (decl_file, sym) = project.resolve(&file, name).unwrap();
    let schema = ctx.symbol_to_schema(&decl_file, &sym);
    (schema, components.schemas)
}

/// Lower `name` from `main.ts`, after writing `dto.ts` next to it, as a
/// component, returning its `$ref` and every component.
fn lower_component(dto: &str, main: &str, name: &str) -> (Value, IndexMap<String, Value>) {
    let (project, dir) = project_from(&[("dto.ts", dto), ("main.ts", main)]);
    let mut components = ComponentSchemas::default();
    let mut ctx = SchemaCtx {
        project: &project,
        components: &mut components,
        type_env: None,
        inline_generics: false,
        current_owner: None,
        instantiating: Vec::new(),
        passthrough_types: &[],
    };
    let (decl_file, sym) = project.resolve(&dir.join("main.ts"), name).unwrap();
    let schema = ctx.component_ref(&decl_file, name, &sym);
    (schema, components.schemas)
}
