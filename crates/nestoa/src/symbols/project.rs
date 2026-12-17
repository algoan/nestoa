//! The project symbol table and the resolution of names through imports and re-exports.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::parse::ParsedFile;

use super::collect::collect_file_symbols;
use super::enums::{EnumValue, enum_member_values};
use super::resolver::{Resolver, memo};
use super::{ConstInit, FileSymbols, FnDecl, Symbol};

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
    pub(super) fn resolve_module(&self, file: &Path, specifier: &str) -> Option<PathBuf> {
        if specifier.starts_with('.') {
            return self.resolver.relative(file, specifier);
        }
        self.resolve_alias(specifier)
            .or_else(|| self.resolver.package_types(file, specifier))
    }

    /// The in-repo file a specifier names: relative, or through tsconfig
    /// `paths`, which TypeScript never applies to a relative specifier.
    pub(super) fn local_module(&self, file: &Path, specifier: &str) -> Option<PathBuf> {
        if specifier.starts_with('.') {
            self.resolver.relative(file, specifier)
        } else {
            self.resolve_alias(specifier)
        }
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
    pub(super) fn follow_specifier(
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

    /// What `get` finds for the name `file` binds, or in the module a named
    /// import of it leads to: the first declaration visible from `file`,
    /// whatever its kind. `None` for a name `file` doesn't bind itself, such
    /// as a `let` or one only `export *` re-exports, and for a namespace
    /// import, which is the whole module.
    pub fn resolve_value<T>(
        &self,
        file: &Path,
        name: &str,
        get: &dyn Fn(&FileSymbols, &str) -> Option<T>,
    ) -> Option<(PathBuf, T)> {
        let fs = self.symbols.get(file)?;
        let bound = fs.consts.contains_key(name)
            || fs.declared.contains_key(name)
            || fs.functions.contains_key(name)
            || fs.namespaces.contains_key(name)
            || fs.imports.get(name).is_some_and(|b| !b.is_namespace);
        if !bound {
            return None;
        }
        let mut visited = std::collections::HashSet::new();
        self.resolve_value_inner(file, name, false, &mut visited, get)
    }

    pub(super) fn resolve_const_inner(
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
    pub(super) fn resolve_inner(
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
