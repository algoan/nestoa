//! Tests of interceptor response and request-body rewriting.

use super::*;
use crate::config::Config;
use crate::parse::ParsingContext;
use crate::routes::{Extractor, Route};
use crate::schema::ComponentSchemas;
use std::path::PathBuf;
use swc_ecma_ast::{Decl, ModuleItem, Stmt};

mod chains;
mod generics;
mod pagination;
mod unify;

/// Write `files` into a fresh temp dir and build a `Project` from them.
/// Returns the project, the dir, and the absolute paths in order.
fn build(name: &str, files: &[(&str, &str)]) -> (Project, PathBuf, Vec<PathBuf>) {
    let dir = std::env::temp_dir().join(format!("nestoa-intc-{}-{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let parser = ParsingContext::default();
    let mut project = Project::default();
    let mut paths = Vec::new();
    for (rel, body) in files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        project.add(parser.parse_file(&path).unwrap());
        paths.push(path);
    }
    (project, dir, paths)
}

/// Run the route extractor and return the routes plus collected components.
fn extract(
    config: &Config,
    project: &Project,
    entry: &[PathBuf],
) -> (Vec<Route>, ComponentSchemas) {
    let mut components = ComponentSchemas::default();
    let routes = {
        let mut ex = Extractor {
            config,
            bootstrap: &crate::globalprefix::Bootstrap::default(),
            project,
            entry_files: entry,
            components: &mut components,
        };
        ex.extract_all()
    };
    (routes, components)
}

/// Parse a single TS type fragment by wrapping it in a type alias.
fn parse_ty(dir: &Path, parser: &ParsingContext, name: &str, frag: &str) -> TsType {
    let path = dir.join(format!("{name}.ts"));
    std::fs::write(&path, format!("type _Q = {frag};")).unwrap();
    let pf = parser.parse_file(&path).unwrap();
    for item in &pf.module.body {
        if let ModuleItem::Stmt(Stmt::Decl(Decl::TsTypeAlias(a))) = item {
            return (*a.type_ann).clone();
        }
    }
    panic!("no type alias parsed from `{frag}`");
}

const PROJECT_DTO: &str = "export class Project { id: string; name?: string; }";

fn paginated_controller(ret: &str) -> String {
    format!(
        r#"
        import {{ PaginationBodyInterceptor, DataToPaginate }} from './pagination';
        import {{ Project }} from './project.dto';

        @Controller('projects')
        export class ProjectsController {{
            @Get()
            @UseInterceptors(new PaginationBodyInterceptor({{ perPageName: 'limit' }}))
            public async findAll(): {ret} {{
                return null as any;
            }}
        }}
    "#
    )
}
