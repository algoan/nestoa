//! Tests of route extraction and of the OpenAPI document built from the routes.

use super::*;
use indexmap::IndexMap;
use serde_json::json;

use crate::errors;

use super::paths::{concrete_paths, join_paths, path_matches_suffix};

mod controllers;
mod document;
mod error_responses;
mod generated_projects;
mod params;
mod paths;
mod properties;
mod response_bodies;
mod responses;
mod uploads;

/// Build a `Project` from a set of in-memory files, then extract routes +
/// components.
fn extract_from(
    name: &str,
    files: &[(&str, &str)],
    entry_rel: &str,
) -> (Vec<Route>, crate::schema::ComponentSchemas) {
    extract_with(name, files, &[entry_rel], crate::config::Config::default())
}

/// `extract_from` with several entry files and a config, detecting the
/// bootstrap in the entry files as `main` does.
fn extract_with(
    name: &str,
    files: &[(&str, &str)],
    entries: &[&str],
    mut config: crate::config::Config,
) -> (Vec<Route>, crate::schema::ComponentSchemas) {
    use crate::parse::ParsingContext;
    use crate::schema::ComponentSchemas;

    let dir = std::env::temp_dir().join(format!("nestoa-rmap-{}-{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();

    let parser = ParsingContext::default();
    let mut project = Project::default();
    let mut entry = Vec::new();
    for (rel, body) in files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        project.add(parser.parse_file(&path).unwrap());
        if entries.contains(rel) {
            entry.push(path);
        }
    }

    let mut bootstrap =
        crate::globalprefix::detect(&project, &entry, &dir, config.base_path.is_none());
    if config.base_path.is_none() {
        config.base_path = bootstrap.prefix.take();
    }
    let mut components = ComponentSchemas::default();
    let routes = {
        let mut ex = Extractor {
            config: &config,
            bootstrap: &bootstrap,
            project: &project,
            entry_files: &entry,
            components: &mut components,
        };
        ex.extract_all()
    };
    (routes, components)
}

/// Extract the routes of a single in-memory controller file.
fn extract_routes(name: &str, body: &str) -> Vec<Route> {
    extract_from(name, &[("ctrl.ts", body)], "ctrl.ts").0
}

fn find<'r>(routes: &'r [Route], method: HttpMethod, path: &str) -> &'r Route {
    routes
        .iter()
        .find(|r| r.method == method && r.path == path)
        .unwrap_or_else(|| panic!("no {method:?} {path}"))
}

/// Minimal route with a 200 status and no body/params, for output-ordering tests.
fn route(method: HttpMethod, path: &str) -> Route {
    Route {
        method,
        path: path.to_string(),
        summary: None,
        description: None,
        deprecated: false,
        parameters: vec![],
        request_body: None,
        response: None,
        response_media_type: JSON.to_string(),
        status_code: 200,
        redirect: false,
        security: AuthRequirement::None,
        tags: vec![],
        errors: BTreeMap::new(),
        catch_all: false,
        handler: format!("Test.{}", method.as_lower()),
        file: PathBuf::from("test.ts"),
    }
}

/// The document of one in-memory controller file, under `config`.
fn document_with(name: &str, body: &str, config: Config) -> Value {
    let (routes, components) =
        extract_with(name, &[("ctrl.ts", body)], &["ctrl.ts"], config.clone());
    to_openapi(&config, &routes, components)
}

fn document(name: &str, body: &str) -> Value {
    document_with(name, body, Config::default())
}

fn status_codes(doc: &Value, path: &str, method: &str) -> Vec<String> {
    doc["paths"][path][method]["responses"]
        .as_object()
        .unwrap_or_else(|| panic!("no {method} {path} in {doc}"))
        .keys()
        .cloned()
        .collect()
}
