//! Tests of generic and recursive types instantiated through an interceptor.

use super::*;

const TWO_ROUTE_CONTROLLER: &str = r#"
    import { PaginationBodyInterceptor, DataToPaginate } from './pagination';
    import { Project } from './project.dto';
    import { Widget } from './widget.dto';

    @Controller('things')
    export class ThingsController {
        @Get('projects')
        @UseInterceptors(new PaginationBodyInterceptor({ perPageName: 'limit' }))
        public async projects(): Promise<DataToPaginate<Project>> {
            return null as any;
        }

        @Get('widgets')
        @UseInterceptors(new PaginationBodyInterceptor({ perPageName: 'limit' }))
        public async widgets(): Promise<DataToPaginate<Widget>> {
            return null as any;
        }
    }
"#;

const SAME_TYPE_TWO_ROUTE_CONTROLLER: &str = r#"
    import { PaginationBodyInterceptor, DataToPaginate } from './pagination';
    import { Project } from './project.dto';

    @Controller('things')
    export class ThingsController {
        @Get('a')
        @UseInterceptors(new PaginationBodyInterceptor({ perPageName: 'limit' }))
        public async a(): Promise<DataToPaginate<Project>> {
            return null as any;
        }

        @Get('b')
        @UseInterceptors(new PaginationBodyInterceptor({ perPageName: 'limit' }))
        public async b(): Promise<DataToPaginate<Project>> {
            return null as any;
        }
    }
"#;

/// Mirrors `schema::MAX_INSTANTIATION_DEPTH`.
const MAX_NEST_LEVELS: usize = 4;

const PAIR_DTS: &str = r#"
    export interface DataToPaginate<T> {
        resources: T[];
    }
    export interface Pair<A> {
        a: A;
        other: Pair<string>;
    }
    interface PaginatedData<T> {
        resources: Pair<T>[];
    }
    export declare class PaginationBodyInterceptor<T>
        implements NestInterceptor<DataToPaginate<T>, PaginatedData<T>> {
        intercept(): unknown;
    }
"#;

const POLY_NEST_DTS: &str = r#"
    export interface DataToPaginate<T> {
        resources: T[];
    }
    export interface Nest<T> {
        child: Nest<Nest<T>>;
    }
    interface PaginatedData<T> {
        resources: Nest<T>[];
    }
    export declare class PaginationBodyInterceptor<T>
        implements NestInterceptor<DataToPaginate<T>, PaginatedData<T>> {
        intercept(): unknown;
    }
"#;

const NESTED_BOX_DTS: &str = r#"
    export interface DataToPaginate<T> {
        resources: T[];
    }
    interface Box<U> {
        value: U;
    }
    export declare class PaginationBodyInterceptor<T>
        implements NestInterceptor<DataToPaginate<T>, Box<Box<T>>> {
        intercept(): unknown;
    }
"#;

const TREE_DTS: &str = r#"
    export interface TreeNode<T> {
        value: T;
        children: TreeNode<T>[];
    }
    interface PaginatedData<T> {
        resources: TreeNode<T>[];
    }
    export interface DataToPaginate<T> {
        resources: T[];
    }
    export declare class PaginationBodyInterceptor<T>
        implements NestInterceptor<DataToPaginate<T>, PaginatedData<T>> {
        intercept(): unknown;
    }
"#;

/// A generic type that reaches itself (`TreeNode<T>` holding `TreeNode<T>[]`)
/// cannot be inlined to a finite schema. Reached through an interceptor's
/// `Out`, instantiation used to re-enter it without a guard and recurse
/// until the stack was exhausted (SIGABRT). It now becomes one component
/// per argument binding, self-referential on the wire.
/// A polymorphically recursive type — `Nest<T>` holding `Nest<Nest<T>>` —
/// produces a *fresh* argument binding at every level, so it never repeats
/// an instantiation and cannot terminate on its own. Each level is lowered
/// faithfully up to `MAX_INSTANTIATION_DEPTH`, then folded back onto the
/// outermost instance so the schema closes.
#[test]
fn polymorphically_recursive_generic_terminates() {
    let (project, _dir, paths) = build(
        "polynest",
        &[
            ("pagination.d.ts", POLY_NEST_DTS),
            ("project.dto.ts", PROJECT_DTO),
            (
                "projects.controller.ts",
                &paginated_controller("Promise<DataToPaginate<Project>>"),
            ),
        ],
    );
    let config = Config::default();
    let (routes, components) = extract(&config, &project, &[paths[2].clone()]);

    let entry = routes
        .iter()
        .find(|r| r.path == "/projects")
        .and_then(|r| r.response.as_ref())
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.get("resources"))
        .and_then(|r| r.get("items"))
        .and_then(|i| i.get("$ref"))
        .and_then(|v| v.as_str())
        .expect("element $ref");

    // Walk `child` from the entry point: the chain must close onto a
    // component already seen rather than run off, and do so within the
    // depth bound.
    let mut seen: Vec<String> = Vec::new();
    let mut cursor = entry.rsplit('/').next().unwrap().to_string();
    loop {
        if seen.contains(&cursor) {
            break;
        }
        seen.push(cursor.clone());
        assert!(seen.len() <= 8, "chain did not close: {seen:?}");
        let node = components
            .schemas
            .get(&cursor)
            .unwrap_or_else(|| panic!("missing component {cursor}"));
        cursor = node
            .get("properties")
            .and_then(|p| p.get("child"))
            .and_then(|c| c.get("$ref"))
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("{cursor}.child is not a $ref"))
            .rsplit('/')
            .next()
            .unwrap()
            .to_string();
    }
    assert_eq!(seen.len(), MAX_NEST_LEVELS, "expanded to the depth bound");
}

/// A declaration referring to itself with *different* arguments is not
/// recursion: `Pair<A>` holding `other: Pair<string>` must lower that field
/// as its own instantiation, keeping `string`. Guarding on the declaration
/// alone collapsed it onto the enclosing `Pair<Project>`, so `other.a` came
/// out as `Project`.
#[test]
fn same_declaration_with_other_arguments_is_not_recursion() {
    let (project, _dir, paths) = build(
        "pairargs",
        &[
            ("pagination.d.ts", PAIR_DTS),
            ("project.dto.ts", PROJECT_DTO),
            (
                "projects.controller.ts",
                &paginated_controller("Promise<DataToPaginate<Project>>"),
            ),
        ],
    );
    let config = Config::default();
    let (routes, components) = extract(&config, &project, &[paths[2].clone()]);

    let outer = routes
        .iter()
        .find(|r| r.path == "/projects")
        .and_then(|r| r.response.as_ref())
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.get("resources"))
        .and_then(|r| r.get("items"))
        .expect("element schema");

    // The outer binding keeps its own argument...
    assert_eq!(
        outer
            .get("properties")
            .and_then(|p| p.get("a"))
            .and_then(|a| a.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/Project"),
    );
    // ...and `other` resolves to a *separate* instance bound to `string`.
    let other = outer
        .get("properties")
        .and_then(|p| p.get("other"))
        .and_then(|o| o.get("$ref"))
        .and_then(|v| v.as_str())
        .expect("other $ref")
        .rsplit('/')
        .next()
        .unwrap();
    let inner = components.schemas.get(other).expect("inner instance");
    assert_eq!(
        inner
            .get("properties")
            .and_then(|p| p.get("a"))
            .and_then(|a| a.get("type"))
            .and_then(|v| v.as_str()),
        Some("string"),
        "the inner instantiation keeps its own `string` argument",
    );
}

/// Two routes binding the same recursive generic to the *same* element type
/// must share one component. `instantiating` is per-`SchemaCtx` and a
/// context is built per interceptor rewrite, so without the completed-
/// instantiation map on `ComponentSchemas` the second route lowered a
/// duplicate under a fresh name (`TreeNodeProject2`).
#[test]
fn identical_recursive_instantiations_share_one_component() {
    let (project, _dir, paths) = build(
        "rectree3",
        &[
            ("pagination.d.ts", TREE_DTS),
            ("project.dto.ts", PROJECT_DTO),
            ("things.controller.ts", SAME_TYPE_TWO_ROUTE_CONTROLLER),
        ],
    );
    let config = Config::default();
    let (routes, components) = extract(&config, &project, &[paths[2].clone()]);

    let element = |path: &str| -> String {
        routes
            .iter()
            .find(|r| r.path == path)
            .and_then(|r| r.response.as_ref())
            .and_then(|s| s.get("properties"))
            .and_then(|p| p.get("resources"))
            .and_then(|r| r.get("items"))
            .and_then(|i| i.get("$ref"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(element("/things/a"), "#/components/schemas/TreeNodeProject");
    assert_eq!(
        element("/things/a"),
        element("/things/b"),
        "both routes reuse one component",
    );
    let dupes: Vec<&String> = components
        .schemas
        .keys()
        .filter(|k| k.starts_with("TreeNode"))
        .collect();
    assert_eq!(
        dupes,
        vec!["TreeNodeProject"],
        "no near-duplicate component"
    );
}

#[test]
fn recursive_generic_under_interceptor_terminates() {
    let (project, _dir, paths) = build(
        "rectree",
        &[
            ("pagination.d.ts", TREE_DTS),
            ("project.dto.ts", PROJECT_DTO),
            (
                "projects.controller.ts",
                &paginated_controller("Promise<DataToPaginate<Project>>"),
            ),
        ],
    );
    let config = Config::default();
    let (routes, components) = extract(&config, &project, &[paths[2].clone()]);

    let route = routes.iter().find(|r| r.path == "/projects").unwrap();
    let resp = route.response.as_ref().expect("response schema");
    assert_eq!(
        resp.get("properties")
            .and_then(|p| p.get("resources"))
            .and_then(|r| r.get("items"))
            .and_then(|i| i.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/TreeNodeProject"),
        "the recursive element is a component named after its argument",
    );

    let node = components
        .schemas
        .get("TreeNodeProject")
        .expect("recursive component registered");
    // The argument is bound concretely...
    assert_eq!(
        node.get("properties")
            .and_then(|p| p.get("value"))
            .and_then(|v| v.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/Project"),
    );
    // ...and the self reference points back at the same component, which is
    // the finite form of a recursive schema.
    assert_eq!(
        node.get("properties")
            .and_then(|p| p.get("children"))
            .and_then(|c| c.get("items"))
            .and_then(|i| i.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/TreeNodeProject"),
    );
}

/// Two routes instantiating the same recursive generic with different
/// element types must not share one component: keying the in-progress
/// instantiation on the declaration alone made the second route's children
/// reference the first route's tree.
#[test]
fn recursive_generic_keeps_each_element_type_apart() {
    let (project, _dir, paths) = build(
        "rectree2",
        &[
            ("pagination.d.ts", TREE_DTS),
            ("project.dto.ts", PROJECT_DTO),
            ("widget.dto.ts", "export class Widget { sku: string; }"),
            ("things.controller.ts", TWO_ROUTE_CONTROLLER),
        ],
    );
    let config = Config::default();
    let (routes, components) = extract(&config, &project, &[paths[3].clone()]);

    let element = |path: &str| -> String {
        routes
            .iter()
            .find(|r| r.path == path)
            .and_then(|r| r.response.as_ref())
            .and_then(|s| s.get("properties"))
            .and_then(|p| p.get("resources"))
            .and_then(|r| r.get("items"))
            .and_then(|i| i.get("$ref"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let projects = element("/things/projects");
    let widgets = element("/things/widgets");
    assert_ne!(
        projects, widgets,
        "each element type gets its own component"
    );
    assert_eq!(projects, "#/components/schemas/TreeNodeProject");
    assert_eq!(widgets, "#/components/schemas/TreeNodeWidget");

    // Each component binds its own element type, and recurses into itself.
    for (component, element) in [("TreeNodeProject", "Project"), ("TreeNodeWidget", "Widget")] {
        let node = components.schemas.get(component).expect(component);
        assert_eq!(
            node.get("properties")
                .and_then(|p| p.get("value"))
                .and_then(|v| v.get("$ref"))
                .and_then(|v| v.as_str()),
            Some(format!("#/components/schemas/{element}").as_str()),
        );
        assert_eq!(
            node.get("properties")
                .and_then(|p| p.get("children"))
                .and_then(|c| c.get("items"))
                .and_then(|i| i.get("$ref"))
                .and_then(|v| v.as_str()),
            Some(format!("#/components/schemas/{component}").as_str()),
        );
    }
}

/// `Box<Box<T>>` is finite nesting, not recursion. Marking the declaration
/// active before lowering its arguments made the inner reference look
/// re-entrant, stranding the callee's own parameter unbound.
#[test]
fn repeated_generic_in_arguments_is_not_recursion() {
    let (project, _dir, paths) = build(
        "boxbox",
        &[
            ("pagination.d.ts", NESTED_BOX_DTS),
            ("project.dto.ts", PROJECT_DTO),
            (
                "projects.controller.ts",
                &paginated_controller("Promise<DataToPaginate<Project>>"),
            ),
        ],
    );
    let config = Config::default();
    let (routes, _components) = extract(&config, &project, &[paths[2].clone()]);

    let resp = routes
        .iter()
        .find(|r| r.path == "/projects")
        .and_then(|r| r.response.as_ref())
        .expect("response schema");
    // Both levels inline, and the innermost value is the bound element.
    assert_eq!(
        resp.get("properties")
            .and_then(|p| p.get("value"))
            .and_then(|v| v.get("properties"))
            .and_then(|p| p.get("value"))
            .and_then(|v| v.get("$ref"))
            .and_then(|v| v.as_str()),
        Some("#/components/schemas/Project"),
    );
    let flat = serde_json::to_string(resp).unwrap();
    assert!(
        !flat.contains("x-unresolved"),
        "no parameter left unbound: {flat}"
    );
}
