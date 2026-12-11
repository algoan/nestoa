//! Indexing of a parsed file's declarations, constants, imports and exports.

use std::sync::Arc;

use swc_ecma_ast::{
    Class, Decl, DefaultDecl, ExportDecl, ExportDefaultDecl, ExportSpecifier, ImportDecl,
    ImportSpecifier, Module, ModuleDecl, ModuleItem, Stmt, TsEnumDecl, TsInterfaceDecl,
    TsTypeAliasDecl,
};

use crate::parse::ParsedFile;

use super::{
    ConstInit, FileSymbols, FnDecl, ImportBinding, Interface, Shared, Symbol, class_of,
    declaration, item_at, namespace_block,
};

pub fn collect_file_symbols(parsed: &ParsedFile) -> FileSymbols {
    let mut fs = FileSymbols {
        is_declaration_file: crate::parse::is_declaration_file(&parsed.path),
        ..FileSymbols::default()
    };
    collect_items(&parsed.module, &parsed.module.body, &[], &mut fs);
    fs
}

/// Index `items`, found at `prefix` in `module` (empty for the module body,
/// else the path to the enclosing namespace), into `fs`.
fn collect_items(
    module: &Arc<Module>,
    items: &[ModuleItem],
    prefix: &[usize],
    fs: &mut FileSymbols,
) {
    for (index, item) in items.iter().enumerate() {
        let path: Arc<[usize]> = prefix.iter().copied().chain([index]).collect();
        if let Some((name, symbol)) = declared_symbol(module, &path) {
            match (fs.declared.get_mut(&name), symbol) {
                (Some(Symbol::Interface(merged)), Symbol::Interface(more)) => {
                    merged.0.extend(more.0);
                }
                // `class Foo` merged with `interface Foo`: keep the class.
                (Some(Symbol::Class(_)), Symbol::Interface(_)) => {}
                (_, symbol) => {
                    fs.declared.insert(name, symbol);
                }
            }
        }
        if let Some((ns, block)) = namespace_block(item) {
            let name = ns
                .id
                .as_ident()
                .map(|i| i.sym.to_string())
                .unwrap_or_default();
            let ambient = fs.is_declaration_file || ns.declare;
            let nested = fs.namespaces.entry(name).or_insert_with(|| FileSymbols {
                is_declaration_file: ambient,
                ..FileSymbols::default()
            });
            collect_items(module, block, &path, nested);
        }
        if let Some(name) = default_export_name(item) {
            fs.local_exports.insert("default".to_string(), name);
        }
        match item {
            ModuleItem::Stmt(Stmt::Decl(decl)) => collect_consts(module, &path, decl, fs),
            ModuleItem::ModuleDecl(md) => match md {
                ModuleDecl::Import(i) => collect_import(i, fs),
                ModuleDecl::ExportDecl(ExportDecl { decl, .. }) => {
                    collect_consts(module, &path, decl, fs);
                    fs.exported.extend(declared_names(decl));
                }
                ModuleDecl::ExportAll(ea) => {
                    fs.star_re_exports
                        .push(ea.src.value.to_string_lossy().into_owned());
                }
                ModuleDecl::ExportNamed(en) => {
                    let src = en
                        .src
                        .as_ref()
                        .map(|s| s.value.to_string_lossy().into_owned());
                    for spec in &en.specifiers {
                        match spec {
                            ExportSpecifier::Named(n) => {
                                let exported_local = match &n.exported {
                                    Some(e) => module_export_name(e),
                                    None => module_export_name(&n.orig),
                                };
                                let orig_name = module_export_name(&n.orig);
                                if let Some(s) = &src {
                                    fs.re_exports.insert(
                                        exported_local,
                                        ImportBinding {
                                            imported: Some(orig_name),
                                            specifier: s.clone(),
                                            is_namespace: false,
                                        },
                                    );
                                } else if exported_local != orig_name {
                                    fs.local_exports.insert(exported_local, orig_name);
                                } else {
                                    fs.exported.insert(orig_name);
                                }
                            }
                            ExportSpecifier::Namespace(ns) => {
                                // `export * as Ns from "./other"`.
                                if let Some(s) = &src {
                                    fs.namespace_re_exports
                                        .insert(module_export_name(&ns.name), s.clone());
                                }
                            }
                            ExportSpecifier::Default(_) => {}
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

/// The names a declaration introduces.
fn declared_names(decl: &Decl) -> Vec<String> {
    match decl {
        Decl::Class(c) => vec![c.ident.sym.to_string()],
        Decl::TsInterface(i) => vec![i.id.sym.to_string()],
        Decl::TsTypeAlias(t) => vec![t.id.sym.to_string()],
        Decl::TsEnum(e) => vec![e.id.sym.to_string()],
        Decl::Fn(f) => vec![f.ident.sym.to_string()],
        Decl::TsModule(m) => {
            m.id.as_ident()
                .map(|i| i.sym.to_string())
                .into_iter()
                .collect()
        }
        Decl::Var(v) => v
            .decls
            .iter()
            .filter_map(|d| d.name.as_ident().map(|i| i.id.sym.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// The local name `export default …` exports: a named class or interface
/// declaration, or an identifier (`export default Account;`, or a CommonJS
/// declaration file's `export = Account;`).
fn default_export_name(item: &ModuleItem) -> Option<String> {
    match item {
        ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(e)) => match &e.decl {
            DefaultDecl::Class(c) => c.ident.as_ref().map(|i| i.sym.to_string()),
            DefaultDecl::TsInterfaceDecl(i) => Some(i.id.sym.to_string()),
            DefaultDecl::Fn(_) => None,
        },
        ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultExpr(
            swc_ecma_ast::ExportDefaultExpr { expr, .. },
        ))
        | ModuleItem::ModuleDecl(ModuleDecl::TsExportAssignment(
            swc_ecma_ast::TsExportAssignment { expr, .. },
        )) => match &**expr {
            swc_ecma_ast::Expr::Ident(i) => Some(i.sym.to_string()),
            _ => None,
        },
        _ => None,
    }
}

/// The named class, interface, type alias or enum the item at `path`
/// declares, if any.
fn declared_symbol(module: &Arc<Module>, path: &Arc<[usize]>) -> Option<(String, Symbol)> {
    fn share<T>(
        module: &Arc<Module>,
        path: &Arc<[usize]>,
        get: fn(&ModuleItem) -> Option<&T>,
    ) -> Shared<T> {
        Shared {
            module: module.clone(),
            path: path.clone(),
            get,
        }
    }
    fn class(item: &ModuleItem) -> Option<&Class> {
        class_of(item).map(|(_, c)| c)
    }
    fn interface(item: &ModuleItem) -> Option<&TsInterfaceDecl> {
        match (declaration(item), item) {
            (Some(Decl::TsInterface(i)), _) => Some(i),
            (
                None,
                ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(ExportDefaultDecl {
                    decl: DefaultDecl::TsInterfaceDecl(i),
                    ..
                })),
            ) => Some(i),
            _ => None,
        }
    }
    fn alias(item: &ModuleItem) -> Option<&TsTypeAliasDecl> {
        match declaration(item)? {
            Decl::TsTypeAlias(t) => Some(t),
            _ => None,
        }
    }
    fn enumeration(item: &ModuleItem) -> Option<&TsEnumDecl> {
        match declaration(item)? {
            Decl::TsEnum(e) => Some(e),
            _ => None,
        }
    }
    let item = item_at(&module.body, path)?;
    if let Some((ident, _)) = class_of(item) {
        let symbol = Symbol::Class(share(module, path, class));
        return Some((ident.sym.to_string(), symbol));
    }
    if let Some(i) = interface(item) {
        let symbol = Symbol::Interface(Interface(vec![share(module, path, interface)]));
        return Some((i.id.sym.to_string(), symbol));
    }
    Some(match declaration(item)? {
        Decl::TsTypeAlias(t) => (
            t.id.sym.to_string(),
            Symbol::TypeAlias(share(module, path, alias)),
        ),
        Decl::TsEnum(e) => (
            e.id.sym.to_string(),
            Symbol::Enum(share(module, path, enumeration)),
        ),
        _ => return None,
    })
}

/// Record each `const NAME = <init>` of the variable declaration at `path`.
/// A `let` or `var` may be reassigned, so its initializer isn't its value.
fn collect_consts(module: &Arc<Module>, path: &Arc<[usize]>, decl: &Decl, fs: &mut FileSymbols) {
    if let Decl::Fn(f) = decl {
        fs.functions
            .entry(f.ident.sym.to_string())
            .or_insert_with(|| FnDecl {
                module: module.clone(),
                paths: Vec::new(),
            })
            .paths
            .push(path.clone());
        return;
    }
    let Decl::Var(v) = decl else { return };
    if v.kind != swc_ecma_ast::VarDeclKind::Const {
        return;
    }
    for (i, d) in v.decls.iter().enumerate() {
        if let (swc_ecma_ast::Pat::Ident(id), Some(_)) = (&d.name, &d.init) {
            let init = ConstInit {
                module: module.clone(),
                path: path.clone(),
                decl: i,
            };
            fs.consts.insert(id.id.sym.to_string(), init);
        }
    }
}

fn collect_import(i: &ImportDecl, fs: &mut FileSymbols) {
    let specifier = i.src.value.to_string_lossy().into_owned();
    for spec in &i.specifiers {
        match spec {
            ImportSpecifier::Named(n) => {
                let local = n.local.sym.to_string();
                let imported = n
                    .imported
                    .as_ref()
                    .map(module_export_name)
                    .unwrap_or_else(|| local.clone());
                fs.imports.insert(
                    local,
                    ImportBinding {
                        imported: Some(imported),
                        specifier: specifier.clone(),
                        is_namespace: false,
                    },
                );
            }
            ImportSpecifier::Default(d) => {
                fs.imports.insert(
                    d.local.sym.to_string(),
                    ImportBinding {
                        imported: Some("default".to_string()),
                        specifier: specifier.clone(),
                        is_namespace: false,
                    },
                );
            }
            ImportSpecifier::Namespace(n) => {
                fs.imports.insert(
                    n.local.sym.to_string(),
                    ImportBinding {
                        imported: None,
                        specifier: specifier.clone(),
                        is_namespace: true,
                    },
                );
            }
        }
    }
}

fn module_export_name(n: &swc_ecma_ast::ModuleExportName) -> String {
    match n {
        swc_ecma_ast::ModuleExportName::Ident(i) => i.sym.to_string(),
        swc_ecma_ast::ModuleExportName::Str(s) => s.value.to_string_lossy().into_owned(),
    }
}
