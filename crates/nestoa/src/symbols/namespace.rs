//! Resolution of namespace-qualified names (`Ns.Member`) through modules and `namespace` blocks.

use std::path::{Path, PathBuf};

use super::project::Project;
use super::{ConstInit, FileSymbols, Symbol};

/// What a namespace name stands for.
enum Namespace {
    /// A whole module (`import * as Ns`, `export * as Ns`).
    Module(PathBuf),
    /// A `namespace` block in a file, by its names, outermost first.
    Block(PathBuf, Vec<String>),
}

impl Project {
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
    pub(super) fn resolve_namespace_const(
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
}
