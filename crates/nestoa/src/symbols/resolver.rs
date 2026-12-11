//! Memoised resolution of module specifiers to the files they load.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hash;
use std::path::{Path, PathBuf};

use super::packages::{ImportMode, package_entry, split_package_specifier};

/// Memoised module resolution: the same modules are imported from many files,
/// and each lookup stats candidate files or reads a `package.json`.
#[derive(Default)]
pub struct Resolver {
    /// Relative import target -> the module file it loads.
    relative: RefCell<HashMap<PathBuf, Option<PathBuf>>>,
    /// tsconfig `paths` specifier -> the module file it loads.
    pub(super) aliases: RefCell<HashMap<String, Option<PathBuf>>>,
    /// `(directory, package)` -> the nearest `node_modules/<package>` from it.
    package_dirs: RefCell<HashMap<(PathBuf, String), Option<PathBuf>>>,
    /// `(package directory, subpath, import mode)` -> its declaration file.
    package_entries: RefCell<HashMap<(PathBuf, String, ImportMode), Option<PathBuf>>>,
}

impl Resolver {
    /// Resolve `./other` relative to `current_file` to an absolute `.ts` path.
    /// Returns None for package imports (e.g. `@nestjs/common`).
    pub fn relative(&self, current_file: &Path, specifier: &str) -> Option<PathBuf> {
        if !specifier.starts_with('.') {
            return None;
        }
        let candidate = current_file.parent()?.join(specifier);
        memo(&self.relative, candidate, |c| module_file(c))
    }

    /// Locate the TypeScript declaration file for a bare package import
    /// (including subpaths), so its exported types can be parsed.
    pub fn package_types(&self, current_file: &Path, specifier: &str) -> Option<PathBuf> {
        let (pkg, subpath) = split_package_specifier(specifier);
        let pkg_dir = self.package_dir(current_file.parent()?, &pkg)?;
        let key = (pkg_dir, subpath, ImportMode::of(current_file));
        memo(&self.package_entries, key, |(dir, subpath, mode)| {
            package_entry(dir, subpath, *mode)
        })
    }

    /// `find_package_dir`, memoised per directory on the way up.
    fn package_dir(&self, dir: &Path, pkg: &str) -> Option<PathBuf> {
        memo(
            &self.package_dirs,
            (dir.to_path_buf(), pkg.to_string()),
            |_| {
                let candidate = dir.join("node_modules").join(pkg);
                if candidate.is_dir() {
                    Some(candidate)
                } else {
                    self.package_dir(dir.parent()?, pkg)
                }
            },
        )
    }
}

pub(super) fn memo<K: Eq + Hash, V: Clone>(
    cache: &RefCell<HashMap<K, V>>,
    key: K,
    compute: impl FnOnce(&K) -> V,
) -> V {
    if let Some(hit) = cache.borrow().get(&key) {
        return hit.clone();
    }
    let value = compute(&key);
    cache.borrow_mut().insert(key, value.clone());
    value
}

/// The file an import of `candidate` loads: its TypeScript counterpart when it
/// names a JavaScript file, else with the usual extensions or `/index` appended,
/// else the path itself.
pub(crate) fn module_file(candidate: &Path) -> Option<PathBuf> {
    substituted_file(candidate)
        .or_else(|| {
            [".ts", ".tsx", ".d.ts"]
                .into_iter()
                .find_map(|ext| existing(with_suffix(candidate, ext)))
        })
        .or_else(|| {
            // Joined, not suffixed: a verbatim `\\?\` Windows path takes `/`
            // literally.
            ["index.ts", "index.tsx", "index.d.ts"]
                .into_iter()
                .find_map(|index| existing(candidate.join(index)))
        })
        .or_else(|| existing(candidate.to_path_buf()))
}

/// The TypeScript file a `.js`/`.mjs`/`.cjs`/`.jsx` path stands for, as
/// TypeScript substitutes extensions (`a.mjs` -> `a.mts`, then `a.d.mts`).
fn substituted_file(path: &Path) -> Option<PathBuf> {
    const SUBSTITUTIONS: [(&str, &[&str]); 4] = [
        (".mjs", &[".mts", ".d.mts"]),
        (".cjs", &[".cts", ".d.cts"]),
        (".jsx", &[".tsx", ".d.ts"]),
        (".js", &[".ts", ".tsx", ".d.ts"]),
    ];
    let name = path.to_str()?;
    let (stem, replacements) = SUBSTITUTIONS
        .iter()
        .find_map(|(js, ts)| Some((name.strip_suffix(js)?, *ts)))?;
    replacements
        .iter()
        .find_map(|ext| existing(PathBuf::from(format!("{stem}{ext}"))))
}

/// `path` itself when it names a TypeScript file, or its substituted
/// TypeScript file when it names a JavaScript one, whichever exists.
pub(super) fn typescript_file(path: &Path) -> Option<PathBuf> {
    let is_ts = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e, "ts" | "tsx" | "mts" | "cts"));
    if is_ts {
        existing(path.to_path_buf())
    } else {
        substituted_file(path)
    }
}

pub(super) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_os_string();
    p.push(suffix);
    PathBuf::from(p)
}

pub(super) fn existing(path: PathBuf) -> Option<PathBuf> {
    path.is_file().then(|| path.canonicalize().unwrap_or(path))
}
