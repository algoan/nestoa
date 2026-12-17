use std::collections::HashMap;
use std::sync::Arc;

use swc_ecma_ast::{
    Class, Decl, DefaultDecl, ExportDecl, ExportDefaultDecl, Ident, Module, ModuleDecl, ModuleItem,
    Stmt, TsEnumDecl, TsInterfaceDecl, TsTypeAliasDecl,
};

mod collect;
mod enums;
mod namespace;
mod packages;
mod project;
mod resolver;

pub use enums::{EnumValue, enum_member_values};
pub(crate) use packages::find_package_dir;
pub use packages::{package_name, split_package_specifier};
pub use project::Project;
pub(crate) use resolver::module_file;

/// One exported (or top-level) named declaration in a file. Indexed by name
/// within the file.
#[derive(Clone)]
pub enum Symbol {
    Interface(Interface),
    TypeAlias(Shared<TsTypeAliasDecl>),
    Enum(Shared<TsEnumDecl>),
    Class(Shared<Class>),
}

impl Symbol {
    /// The name the declaration itself was given, whatever it is imported as.
    pub fn name(&self) -> String {
        match self {
            Symbol::Interface(i) => i.id.sym.to_string(),
            Symbol::TypeAlias(t) => t.id.sym.to_string(),
            Symbol::Enum(e) => e.id.sym.to_string(),
            Symbol::Class(c) => {
                class_of(c.item()).map_or_else(String::new, |(id, _)| id.sym.to_string())
            }
        }
    }
}

/// Every declaration of one interface in a file, in source order, which
/// TypeScript merges into one. Dereferences to the first.
#[derive(Clone)]
pub struct Interface(Vec<Shared<TsInterfaceDecl>>);

impl Interface {
    pub fn decls(&self) -> impl Iterator<Item = &TsInterfaceDecl> {
        self.0.iter().map(|d| &**d)
    }
}

impl std::ops::Deref for Interface {
    type Target = TsInterfaceDecl;

    fn deref(&self) -> &TsInterfaceDecl {
        &self.0[0]
    }
}

/// A top-level declaration of a parsed module, shared with the module rather
/// than copied out of it. Dereferences to the declaration.
#[derive(Clone)]
pub struct Shared<T: 'static> {
    module: Arc<Module>,
    /// The item's index in the module body, then in each enclosing namespace.
    path: Arc<[usize]>,
    get: fn(&ModuleItem) -> Option<&T>,
}

impl<T> Shared<T> {
    fn item(&self) -> &ModuleItem {
        item_at(&self.module.body, &self.path).expect("a symbol's path names a module item")
    }
}

fn item_at<'a>(items: &'a [ModuleItem], path: &[usize]) -> Option<&'a ModuleItem> {
    let (first, rest) = path.split_first()?;
    let item = items.get(*first)?;
    if rest.is_empty() {
        Some(item)
    } else {
        item_at(namespace_block(item)?.1, rest)
    }
}

/// `namespace Name { … }` (exported or `declare`d): its name and items.
fn namespace_block(item: &ModuleItem) -> Option<(&swc_ecma_ast::TsModuleDecl, &[ModuleItem])> {
    let Decl::TsModule(m) = declaration(item)? else {
        return None;
    };
    match m.body.as_ref()? {
        swc_ecma_ast::TsNamespaceBody::TsModuleBlock(b) if m.id.is_ident() => Some((m, &b.body)),
        _ => None,
    }
}

impl<T> std::ops::Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        (self.get)(self.item()).expect("a symbol's module item holds its declaration")
    }
}

fn declaration(item: &ModuleItem) -> Option<&Decl> {
    match item {
        ModuleItem::Stmt(Stmt::Decl(decl))
        | ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(ExportDecl { decl, .. })) => Some(decl),
        _ => None,
    }
}

/// A named class declaration, `export default class X` included.
fn class_of(item: &ModuleItem) -> Option<(&Ident, &Class)> {
    match (declaration(item), item) {
        (Some(Decl::Class(c)), _) => Some((&c.ident, &c.class)),
        (
            None,
            ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(ExportDefaultDecl {
                decl: DefaultDecl::Class(c),
                ..
            })),
        ) => Some((c.ident.as_ref()?, &c.class)),
        _ => None,
    }
}

#[derive(Clone)]
pub struct ImportBinding {
    /// The exported name on the other side (`default` for a default import).
    /// None for a namespace import.
    pub imported: Option<String>,
    /// Raw module specifier (e.g. "./foo", "@nestjs/common").
    pub specifier: String,
    /// `import * as Ns from "..."` — the binding names the whole module.
    pub is_namespace: bool,
}

#[derive(Clone, Default)]
pub struct FileSymbols {
    pub declared: HashMap<String, Symbol>,
    /// Constants with an initializer (`export const MULTI_STATUS = 207`,
    /// `const ROUTES = { LIST: 'list' }`), so decorator arguments that name
    /// them (`@HttpCode(MULTI_STATUS)`, `@Get(ROUTES.LIST)`) can be evaluated.
    pub consts: HashMap<String, ConstInit>,
    /// Top-level function declarations, by name.
    pub functions: HashMap<String, FnDecl>,
    pub imports: HashMap<String, ImportBinding>,
    /// `export { Foo } from "./other"` re-exports: local-name -> ImportBinding
    pub re_exports: HashMap<String, ImportBinding>,
    /// `export * from "./other"` re-export targets.
    pub star_re_exports: Vec<String>,
    /// `export * as Ns from "./other"` — namespace name -> module specifier.
    pub namespace_re_exports: HashMap<String, String>,
    /// `export { Local as Exported }` without `from`: exported name -> the
    /// local declaration or import it names.
    pub local_exports: HashMap<String, String>,
    /// Declarations and imports exported under their own name (`export class
    /// X`, `export { X }`). Unused for a declaration file, which exports all.
    pub exported: std::collections::HashSet<String>,
    pub is_declaration_file: bool,
    /// `namespace Name { … }` blocks, merged by name: their own declarations.
    pub namespaces: HashMap<String, FileSymbols>,
}

impl FileSymbols {
    /// Whether another module importing `name` from this one sees this
    /// module's own declaration or import of it.
    fn exports(&self, name: &str) -> bool {
        self.is_declaration_file || self.exported.contains(name)
    }
}

/// The initializer of a top-level variable, shared with its module.
#[derive(Clone)]
pub struct ConstInit {
    module: Arc<Module>,
    path: Arc<[usize]>,
    decl: usize,
}

impl ConstInit {
    pub fn init(&self) -> &swc_ecma_ast::Expr {
        self.declarator()
            .init
            .as_deref()
            .expect("a const has an initializer")
    }

    /// Whether the variable declares its type (`const X: T = …`), which then
    /// replaces the type of its initializer.
    pub fn is_annotated(&self) -> bool {
        matches!(&self.declarator().name, swc_ecma_ast::Pat::Ident(id) if id.type_ann.is_some())
    }

    /// Whether the variable is declared inside a `namespace`, whose own
    /// declarations its initializer may name.
    pub fn in_namespace(&self) -> bool {
        self.path.len() > 1
    }

    fn declarator(&self) -> &swc_ecma_ast::VarDeclarator {
        let item = item_at(&self.module.body, &self.path).expect("a const's path names an item");
        let Some(Decl::Var(v)) = declaration(item) else {
            unreachable!("a const's item is a variable declaration")
        };
        &v.decls[self.decl]
    }
}

/// The declarations of a top-level function, its overloads included,
/// shared with their module.
#[derive(Clone)]
pub struct FnDecl {
    module: Arc<Module>,
    paths: Vec<Arc<[usize]>>,
}

impl FnDecl {
    /// The return type every callable signature declares.
    pub fn return_type(&self) -> Option<&swc_ecma_ast::TsType> {
        let functions: Vec<&swc_ecma_ast::Function> = self
            .paths
            .iter()
            .filter_map(
                |path| match declaration(item_at(&self.module.body, path)?) {
                    Some(Decl::Fn(f)) => Some(&*f.function),
                    _ => None,
                },
            )
            .collect();
        crate::events::callable_return(
            functions
                .into_iter()
                .map(|f| (f.body.is_some(), f.return_type.as_deref())),
        )
    }
}

#[cfg(test)]
mod tests;
