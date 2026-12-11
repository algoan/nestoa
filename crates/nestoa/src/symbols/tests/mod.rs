//! Tests of symbol collection and module resolution.

use super::*;
use crate::symbols::resolver::Resolver;
use std::path::{Path, PathBuf};

mod packages;
mod resolution;

/// Write a package under a fresh temp dir and return a consumer file
/// sitting next to its `node_modules`.
fn package(name: &str, manifest: &str, files: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nestoa-pkg-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pkg = dir.join("node_modules/lib");
    for rel in files {
        let path = pkg.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "export interface X { a: string; }").unwrap();
    }
    std::fs::write(pkg.join("package.json"), manifest).unwrap();
    let consumer = dir.join("src/file.ts");
    std::fs::create_dir_all(consumer.parent().unwrap()).unwrap();
    std::fs::write(&consumer, "").unwrap();
    consumer
}

/// Write `files` under a fresh temp dir and parse every `.ts` among them
/// into a project. Returns the (canonical) dir and the project.
fn project(name: &str, files: &[(&str, &str)]) -> (PathBuf, Project) {
    let dir = std::env::temp_dir().join(format!("nestoa-sym-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (rel, body) in files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let dir = dir.canonicalize().unwrap();
    let parser = crate::parse::ParsingContext::default();
    let mut project = Project::default();
    for (rel, _) in files {
        if rel.ends_with(".ts") {
            project.add(parser.parse_file(&dir.join(rel)).unwrap());
        }
    }
    (dir, project)
}

/// The name of the declaration `name` resolves to from `file`.
fn resolved_name(project: &Project, file: &Path, name: &str) -> Option<String> {
    project.resolve(file, name).map(|(_, s)| s.name())
}

fn resolved(consumer: &Path, specifier: &str) -> Option<String> {
    let path = Resolver::default().package_types(consumer, specifier)?;
    let pkg = consumer
        .parent()?
        .parent()?
        .join("node_modules/lib")
        .canonicalize()
        .ok()?;
    Some(path.strip_prefix(pkg).ok()?.to_string_lossy().into_owned())
}
