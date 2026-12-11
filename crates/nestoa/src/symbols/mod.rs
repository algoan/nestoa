use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use swc_ecma_ast::{
    Class, Decl, DefaultDecl, ExportDecl, ExportDefaultDecl, Ident, Module, ModuleDecl, ModuleItem,
    Stmt, TsEnumDecl, TsInterfaceDecl, TsTypeAliasDecl,
};

use crate::parse::ParsedFile;

mod collect;
mod enums;
mod packages;
mod resolver;

use collect::collect_file_symbols;
pub use enums::{EnumValue, enum_member_values};
pub(crate) use packages::find_package_dir;
pub use packages::{package_name, split_package_specifier};
pub use resolver::Resolver;
use resolver::memo;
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
        let item = item_at(&self.module.body, &self.path).expect("a const's path names an item");
        let Some(Decl::Var(v)) = declaration(item) else {
            unreachable!("a const's item is a variable declaration")
        };
        v.decls[self.decl]
            .init
            .as_deref()
            .expect("a const has an initializer")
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

/// What a namespace name stands for.
enum Namespace {
    /// A whole module (`import * as Ns`, `export * as Ns`).
    Module(PathBuf),
    /// A `namespace` block in a file, by its names, outermost first.
    Block(PathBuf, Vec<String>),
}

/// All files indexed by path.
#[derive(Default)]
pub struct Project {
    pub files: HashMap<PathBuf, ParsedFile>,
    pub symbols: HashMap<PathBuf, FileSymbols>,
    /// TypeScript `compilerOptions.paths` aliases, used to resolve workspace
    /// package imports (e.g. `@acme/core`) to in-repo source.
    pub tsconfig_paths: Option<crate::tsconfig::TsPaths>,
    pub resolver: Resolver,
}

impl Project {
    pub fn add(&mut self, file: ParsedFile) {
        let fs = collect_file_symbols(&file);
        self.symbols.insert(file.path.clone(), fs);
        self.files.insert(file.path.clone(), file);
    }

    /// Resolve a bare specifier through tsconfig `paths` aliases, if any.
    pub fn resolve_alias(&self, specifier: &str) -> Option<PathBuf> {
        memo(&self.resolver.aliases, specifier.to_string(), |s| {
            self.tsconfig_paths.as_ref()?.resolve(s)
        })
    }

    /// Resolve a module specifier (relative, tsconfig-aliased, or node_modules
    /// package) to a file in the symbol table.
    fn resolve_module(&self, file: &Path, specifier: &str) -> Option<PathBuf> {
        if specifier.starts_with('.') {
            return self.resolver.relative(file, specifier);
        }
        self.resolve_alias(specifier)
            .or_else(|| self.resolver.package_types(file, specifier))
    }

    /// The in-repo file a specifier names: relative, or through tsconfig
    /// `paths`, which TypeScript never applies to a relative specifier.
    fn local_module(&self, file: &Path, specifier: &str) -> Option<PathBuf> {
        if specifier.starts_with('.') {
            self.resolver.relative(file, specifier)
        } else {
            self.resolve_alias(specifier)
        }
    }

    /// Resolve a namespace-qualified type `Ns.Member` to the declaring
    /// symbol. `Ns` is a module namespace (`import * as Ns`, `export * as Ns`,
    /// or an import of one) or a TypeScript `namespace Ns { … }`, possibly
    /// nested (`Outer.Inner`).
    pub fn resolve_namespace_member(
        &self,
        file: &Path,
        ns: &str,
        member: &str,
    ) -> Option<(PathBuf, Symbol)> {
        match self.namespace_at(file, ns)? {
            Namespace::Module(module) => {
                self.resolve_inner(&module, member, true, &mut std::collections::HashSet::new())
            }
            Namespace::Block(file, path) => {
                let block = self.namespace_symbols(&file, &path)?;
                let symbol = block
                    .declared
                    .get(member)
                    .filter(|_| block.exports(member))?;
                Some((file, symbol.clone()))
            }
        }
    }

    /// The constant `member` of namespace `ns` (`Routes.LIST`), as
    /// `resolve_namespace_member` finds types.
    fn resolve_namespace_const(
        &self,
        file: &Path,
        ns: &str,
        member: &str,
    ) -> Option<(PathBuf, ConstInit)> {
        match self.namespace_at(file, ns)? {
            Namespace::Module(module) => self.resolve_const_inner(
                &module,
                member,
                true,
                &mut std::collections::HashSet::new(),
            ),
            Namespace::Block(file, path) => {
                let block = self.namespace_symbols(&file, &path)?;
                let c = block.consts.get(member).filter(|_| block.exports(member))?;
                Some((file, c.clone()))
            }
        }
    }

    /// What the possibly dotted namespace name `ns` stands for from `file`.
    fn namespace_at(&self, file: &Path, ns: &str) -> Option<Namespace> {
        let mut parts = ns.split('.');
        let mut visited = std::collections::HashSet::new();
        let mut namespace = self.resolve_namespace(file, parts.next()?, false, &mut visited)?;
        for part in parts {
            namespace = match namespace {
                Namespace::Module(module) => {
                    self.resolve_namespace(&module, part, true, &mut visited)?
                }
                Namespace::Block(file, mut path) => {
                    let parent = self.namespace_symbols(&file, &path)?;
                    if !parent.namespaces.contains_key(part) || !parent.exports(part) {
                        return None;
                    }
                    path.push(part.to_string());
                    Namespace::Block(file, path)
                }
            };
        }
        Some(namespace)
    }

    /// The symbols of the `namespace` block at `path` (outermost name first)
    /// in `file`.
    fn namespace_symbols(&self, file: &Path, path: &[String]) -> Option<&FileSymbols> {
        path.iter()
            .try_fold(self.symbols.get(file)?, |fs, name| fs.namespaces.get(name))
    }

    /// What namespace `ns` names from `file`, following imports and `export *
    /// as` re-exports. `from_importer` as in `resolve_inner`.
    fn resolve_namespace(
        &self,
        file: &Path,
        ns: &str,
        from_importer: bool,
        visited: &mut std::collections::HashSet<(PathBuf, String)>,
    ) -> Option<Namespace> {
        if !visited.insert((file.to_path_buf(), ns.to_string())) {
            return None;
        }
        let fs = self.symbols.get(file)?;
        let visible = !from_importer || fs.exports(ns);
        if visible && fs.namespaces.contains_key(ns) {
            return Some(Namespace::Block(file.to_path_buf(), vec![ns.to_string()]));
        }
        // Local `export * as Ns from "./mod"`.
        if let Some(spec) = fs.namespace_re_exports.get(ns) {
            return self.resolve_module(file, spec).map(Namespace::Module);
        }
        if let Some(local) = fs.local_exports.get(ns) {
            return self.resolve_namespace(file, local, false, visited);
        }
        if let Some(binding) = fs
            .re_exports
            .get(ns)
            .or_else(|| fs.imports.get(ns).filter(|_| visible))
        {
            let target = self.resolve_module(file, &binding.specifier)?;
            return match &binding.imported {
                // `import * as Ns from "spec"` — the target module is the namespace.
                None => Some(Namespace::Module(target)),
                // `import { Ns } from "spec"` — find namespace `Ns` in the target.
                Some(imported) => self.resolve_namespace(&target, imported, true, visited),
            };
        }
        fs.star_re_exports.iter().find_map(|spec| {
            let target = self.resolve_module(file, spec)?;
            self.resolve_namespace(&target, ns, true, visited)
        })
    }

    /// The package a value binding ultimately comes from, and its exported
    /// name there: `import { PartialType as P } from '@nestjs/swagger'` gives
    /// `("@nestjs/swagger", "PartialType")` for `P`. In-repo modules (relative
    /// or tsconfig-aliased barrels, namespace imports) are followed through
    /// their imports and re-exports; a package specifier ends the walk. `None`
    /// for a name not imported from any package, e.g. declared locally.
    pub fn import_origin(&self, file: &Path, name: &str) -> Option<(String, String)> {
        let mut visited = std::collections::HashSet::new();
        self.import_origin_inner(file, name, &mut visited)
    }

    /// `import_origin` for `ns.member`, where `ns` is a namespace: an
    /// `import * as ns`, or an `export * as ns` reached through in-repo
    /// barrels.
    pub fn namespace_member_origin(
        &self,
        file: &Path,
        ns: &str,
        member: &str,
    ) -> Option<(String, String)> {
        let mut seen = std::collections::HashSet::new();
        let (module_file, specifier) = self.namespace_specifier(file, ns, &mut seen)?;
        let mut visited = std::collections::HashSet::new();
        self.follow_specifier(&module_file, &specifier, member, &mut visited)
    }

    /// The module specifier namespace `ns` stands for, and the file it is
    /// written in.
    fn namespace_specifier(
        &self,
        file: &Path,
        ns: &str,
        seen: &mut std::collections::HashSet<(PathBuf, String)>,
    ) -> Option<(PathBuf, String)> {
        if !seen.insert((file.to_path_buf(), ns.to_string())) {
            return None;
        }
        let fs = self.symbols.get(file)?;
        if let Some(spec) = fs.namespace_re_exports.get(ns) {
            return Some((file.to_path_buf(), spec.clone()));
        }
        if let Some(local) = fs.local_exports.get(ns) {
            return self.namespace_specifier(file, local, seen);
        }
        if let Some(binding) = fs.imports.get(ns).or_else(|| fs.re_exports.get(ns)) {
            if binding.is_namespace {
                return Some((file.to_path_buf(), binding.specifier.clone()));
            }
            let target = self.in_repo_module(file, &binding.specifier)?;
            let exported = binding.imported.as_deref().unwrap_or(ns);
            return self.namespace_specifier(&target, exported, seen);
        }
        fs.star_re_exports.iter().find_map(|spec| {
            let target = self.in_repo_module(file, spec)?;
            self.namespace_specifier(&target, ns, seen)
        })
    }

    /// The parsed in-repo module (relative or tsconfig-aliased) a specifier
    /// names. `None` for a package.
    fn in_repo_module(&self, file: &Path, specifier: &str) -> Option<PathBuf> {
        self.local_module(file, specifier)
            .filter(|t| self.symbols.contains_key(t))
    }

    fn import_origin_inner(
        &self,
        file: &Path,
        name: &str,
        visited: &mut std::collections::HashSet<(PathBuf, String)>,
    ) -> Option<(String, String)> {
        if !visited.insert((file.to_path_buf(), name.to_string())) {
            return None;
        }
        let fs = self.symbols.get(file)?;
        if let Some(local) = fs.local_exports.get(name) {
            return self.import_origin_inner(file, local, visited);
        }
        if let Some(b) = fs.imports.get(name).or_else(|| fs.re_exports.get(name))
            && !b.is_namespace
        {
            let imported = b.imported.clone().unwrap_or_else(|| name.to_string());
            return self.follow_specifier(file, &b.specifier, &imported, visited);
        }
        fs.star_re_exports
            .iter()
            .find_map(|spec| self.follow_specifier(file, spec, name, visited))
    }

    /// Continue `import_origin` into `specifier`: into the module when it is
    /// an in-repo one nestoa parsed, otherwise stop at the package.
    fn follow_specifier(
        &self,
        file: &Path,
        specifier: &str,
        name: &str,
        visited: &mut std::collections::HashSet<(PathBuf, String)>,
    ) -> Option<(String, String)> {
        match self.local_module(file, specifier) {
            Some(target) if self.symbols.contains_key(&target) => {
                self.import_origin_inner(&target, name, visited)
            }
            Some(_) => None,
            None => Some((specifier.to_string(), name.to_string())),
        }
    }

    /// Resolve a name referenced inside `file` to the (declaring file, symbol).
    /// A dotted name (`Types.Status`) is a member of a namespace.
    pub fn resolve(&self, file: &Path, name: &str) -> Option<(PathBuf, Symbol)> {
        if let Some((ns, member)) = name.rsplit_once('.') {
            return self.resolve_namespace_member(file, ns, member);
        }
        let mut visited: std::collections::HashSet<(PathBuf, String)> =
            std::collections::HashSet::new();
        self.resolve_inner(file, name, false, &mut visited)
    }

    /// The variable `name` refers to in `file`, following imports and
    /// re-exports, with the file declaring it.
    /// A dotted name (`Routes.LIST`) is a constant of a namespace.
    pub fn resolve_const(&self, file: &Path, name: &str) -> Option<(PathBuf, ConstInit)> {
        if let Some((ns, member)) = name.rsplit_once('.') {
            return self.resolve_namespace_const(file, ns, member);
        }
        let mut visited = std::collections::HashSet::new();
        self.resolve_const_inner(file, name, false, &mut visited)
    }

    /// Resolve the numeric value of `enum_name.member`, following imports the
    /// way type resolution does. A member without an initialiser continues
    /// from the previous numeric one, as in TypeScript.
    pub fn resolve_enum_member_number(
        &self,
        file: &Path,
        enum_name: &str,
        member: &str,
    ) -> Option<f64> {
        let (_, Symbol::Enum(e)) = self.resolve(file, enum_name)? else {
            return None;
        };
        match enum_member_values(&e)
            .into_iter()
            .find(|(name, _)| name == member)?
        {
            (_, Some(EnumValue::Num(v))) => Some(v),
            _ => None,
        }
    }

    /// The function `name` refers to in `file`, following imports and
    /// re-exports, with the file declaring it.
    pub fn resolve_function(&self, file: &Path, name: &str) -> Option<(PathBuf, FnDecl)> {
        let mut visited = std::collections::HashSet::new();
        self.resolve_value_inner(file, name, false, &mut visited, &|fs, n| {
            fs.functions.get(n).cloned()
        })
    }

    fn resolve_const_inner(
        &self,
        file: &Path,
        name: &str,
        from_importer: bool,
        visited: &mut std::collections::HashSet<(PathBuf, String)>,
    ) -> Option<(PathBuf, ConstInit)> {
        self.resolve_value_inner(file, name, from_importer, visited, &|fs, n| {
            fs.consts.get(n).cloned()
        })
    }

    /// The value `get` finds for `name` in `file`, or in the module an import
    /// or re-export of it leads to. `from_importer`: `name` is looked up as an
    /// export of `file`, so a declaration or import it doesn't export is
    /// skipped.
    fn resolve_value_inner<T>(
        &self,
        file: &Path,
        name: &str,
        from_importer: bool,
        visited: &mut std::collections::HashSet<(PathBuf, String)>,
        get: &dyn Fn(&FileSymbols, &str) -> Option<T>,
    ) -> Option<(PathBuf, T)> {
        if !visited.insert((file.to_path_buf(), name.to_string())) {
            return None;
        }
        let fs = self.symbols.get(file)?;
        let visible = !from_importer || fs.exports(name);
        if visible && let Some(c) = get(fs, name) {
            return Some((file.to_path_buf(), c));
        }
        if let Some(local) = fs.local_exports.get(name) {
            return self.resolve_value_inner(file, local, false, visited, get);
        }
        if let Some(binding) = fs
            .re_exports
            .get(name)
            .or_else(|| fs.imports.get(name).filter(|_| visible))
            && let Some(target) = self.resolve_module(file, &binding.specifier)
        {
            let next_name = binding.imported.clone().unwrap_or_else(|| name.to_string());
            if let Some(found) = self.resolve_value_inner(&target, &next_name, true, visited, get) {
                return Some(found);
            }
        }
        for spec in &fs.star_re_exports {
            if let Some(target) = self.resolve_module(file, spec)
                && let Some(found) = self.resolve_value_inner(&target, name, true, visited, get)
            {
                return Some(found);
            }
        }
        None
    }

    /// `from_importer` as in `resolve_const_inner`.
    fn resolve_inner(
        &self,
        file: &Path,
        name: &str,
        from_importer: bool,
        visited: &mut std::collections::HashSet<(PathBuf, String)>,
    ) -> Option<(PathBuf, Symbol)> {
        if !visited.insert((file.to_path_buf(), name.to_string())) {
            return None;
        }
        let fs = self.symbols.get(file)?;
        let visible = !from_importer || fs.exports(name);
        if visible && let Some(sym) = fs.declared.get(name) {
            return Some((file.to_path_buf(), sym.clone()));
        }
        if let Some(local) = fs.local_exports.get(name) {
            return self.resolve_inner(file, local, false, visited);
        }
        if let Some(binding) = fs
            .re_exports
            .get(name)
            .or_else(|| fs.imports.get(name).filter(|_| visible))
            && let Some(target) = self.resolve_module(file, &binding.specifier)
        {
            let next_name = binding.imported.clone().unwrap_or_else(|| name.to_string());
            if let Some(found) = self.resolve_inner(&target, &next_name, true, visited) {
                return Some(found);
            }
        }
        // `export * from './other'` — search each one.
        for spec in &fs.star_re_exports {
            if let Some(target) = self.resolve_module(file, spec)
                && let Some(found) = self.resolve_inner(&target, name, true, visited)
            {
                return Some(found);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
