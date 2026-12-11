//! Resolution of bare package imports to declaration files through `package.json`.

use std::path::{Path, PathBuf};

use crate::tsconfig::best_match;

use super::resolver::{existing, typescript_file, with_suffix};

/// Split a bare module specifier into `(package_name, subpath)`.
/// `"@acme/shared-dto/books"` -> `("@acme/shared-dto", "books")`.
/// `"lodash"` -> `("lodash", "")`.
pub fn split_package_specifier(specifier: &str) -> (String, String) {
    let parts: Vec<&str> = specifier
        .splitn(if specifier.starts_with('@') { 3 } else { 2 }, '/')
        .collect();
    if specifier.starts_with('@') {
        let pkg = format!(
            "{}/{}",
            parts.first().copied().unwrap_or(""),
            parts.get(1).copied().unwrap_or("")
        );
        (pkg, parts.get(2).copied().unwrap_or("").to_string())
    } else {
        (
            parts.first().copied().unwrap_or("").to_string(),
            parts.get(1).copied().unwrap_or("").to_string(),
        )
    }
}

/// The package name portion of a bare specifier (e.g. `@acme/foo/bar` -> `@acme/foo`).
pub fn package_name(specifier: &str) -> String {
    split_package_specifier(specifier).0
}

/// Walk up from `start_dir` looking for `node_modules/<pkg>`.
pub(crate) fn find_package_dir(start_dir: &Path, pkg: &str) -> Option<PathBuf> {
    let mut dir = Some(start_dir);
    while let Some(d) = dir {
        let candidate = d.join("node_modules").join(pkg);
        if candidate.is_dir() {
            return Some(candidate);
        }
        dir = d.parent();
    }
    None
}

/// What an `exports` entry value resolves to.
enum ExportsTarget {
    Found(PathBuf),
    /// No applicable condition or alternative yields an existing file.
    Unmatched,
    /// A `null` was reached first: the entry is excluded.
    Blocked,
}

/// Resolve a package.json `exports` entry value to a TypeScript file the way
/// TypeScript walks it: conditions and array alternatives in declared order,
/// the first that yields a file wins, and a `null` reached first blocks the
/// whole entry, however deeply nested.
fn dts_from_exports_value(
    v: &serde_json::Value,
    mode: ImportMode,
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
) -> ExportsTarget {
    let candidates: Box<dyn Iterator<Item = &serde_json::Value>> = match v {
        serde_json::Value::Null => return ExportsTarget::Blocked,
        serde_json::Value::String(target) => {
            return resolve(target).map_or(ExportsTarget::Unmatched, ExportsTarget::Found);
        }
        serde_json::Value::Array(alternatives) => Box::new(alternatives.iter()),
        serde_json::Value::Object(map) => Box::new(
            map.iter()
                .filter(|(k, _)| condition_applies(k, mode))
                .map(|(_, v)| v),
        ),
        _ => return ExportsTarget::Unmatched,
    };
    for v in candidates {
        match dts_from_exports_value(v, mode, resolve) {
            ExportsTarget::Unmatched => {}
            settled => return settled,
        }
    }
    ExportsTarget::Unmatched
}

/// The module format of an importing file, as far as its extension tells.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ImportMode {
    Esm,
    CommonJs,
    /// A `.ts` file's format depends on tsconfig and the nearest `package.json`.
    Unknown,
}

impl ImportMode {
    pub(super) fn of(importer: &Path) -> Self {
        match importer.extension().and_then(|e| e.to_str()) {
            Some("mts" | "mjs") => Self::Esm,
            Some("cts" | "cjs") => Self::CommonJs,
            _ => Self::Unknown,
        }
    }
}

/// The `exports` conditions TypeScript enables when resolving declarations:
/// `import` or `require` by the importer's format, both when it is unknown.
fn condition_applies(condition: &str, mode: ImportMode) -> bool {
    match condition.strip_prefix("types@") {
        Some(range) => satisfies_ts(range),
        None => match condition {
            "types" | "node" | "default" => true,
            "import" => mode != ImportMode::CommonJs,
            "require" => mode != ImportMode::Esm,
            _ => false,
        },
    }
}

/// Resolve a package subpath to its declaration entry via the `exports` map:
/// the best-matching key (exact, then the longest `*` pattern prefix, as Node
/// picks it), its `*` substituted into the target, which must exist. A blocked
/// entry gives `None` like an unmatched one, so the package layout still
/// applies: node10 resolution ignores `exports`, and nestoa doesn't read
/// `moduleResolution`.
fn types_from_exports(
    json: &serde_json::Value,
    pkg_dir: &Path,
    subpath: &str,
    mode: ImportMode,
) -> Option<PathBuf> {
    let exports = json.get("exports")?;
    let key = if subpath.is_empty() {
        ".".to_string()
    } else {
        format!("./{subpath}")
    };
    let target_in = |target: &str, captured: &str| {
        typescript_file(&pkg_dir.join(target.replace('*', captured).trim_start_matches("./")))
    };
    // A string, array or conditions object is shorthand for `{ ".": … }`.
    let shorthand = match exports {
        serde_json::Value::Object(map) => !map.keys().any(|k| k.starts_with('.')),
        _ => true,
    };
    let (value, captured) = if shorthand {
        (key == ".").then(|| (exports, String::new()))?
    } else {
        let map = exports.as_object()?;
        best_match(map.iter().map(|(k, v)| (k.as_str(), v)), &key, true)?
    };
    match dts_from_exports_value(value, mode, &|t| target_in(t, &captured)) {
        ExportsTarget::Found(path) => Some(path),
        ExportsTarget::Unmatched | ExportsTarget::Blocked => None,
    }
}

/// The TypeScript version `typesVersions` ranges are evaluated against.
const TS_VERSION: [u64; 3] = [5, 9, 0];

/// Resolve a subpath via the legacy `typesVersions` map: the first version
/// range `TS_VERSION` satisfies, as TypeScript picks it, then each target of
/// its best-matching pattern in order.
fn types_from_versions(json: &serde_json::Value, pkg_dir: &Path, subpath: &str) -> Option<PathBuf> {
    let map = json
        .get("typesVersions")?
        .as_object()?
        .iter()
        .find(|(range, _)| satisfies_ts(range))?
        .1
        .as_object()?;
    let (targets, captured) = best_match(map.iter().map(|(k, v)| (k.as_str(), v)), subpath, false)?;
    targets
        .as_array()?
        .iter()
        .filter_map(|t| t.as_str())
        .find_map(|t| {
            let target = pkg_dir.join(t.replace('*', &captured).trim_start_matches("./"));
            declaration_file(&target)
        })
}

/// Whether `TS_VERSION` satisfies a semver range: `||` alternatives of
/// space-separated comparators (`>=4.2 <5`, `*`, `~4.1`, `^4.1`, `4.2.x`). An
/// unparsable comparator never holds.
pub(super) fn satisfies_ts(range: &str) -> bool {
    range.split("||").any(|alt| {
        let alt = alt.trim();
        alt.is_empty() || alt.split_whitespace().all(comparator_holds)
    })
}

fn comparator_holds(comparator: &str) -> bool {
    let (op, version) = ["<=", ">=", "<", ">", "=", "~", "^"]
        .into_iter()
        .find_map(|op| comparator.strip_prefix(op).map(|v| (op, v)))
        .unwrap_or(("", comparator));
    let mut parts: Vec<u64> = Vec::new();
    for part in version.trim_start_matches('v').split('.') {
        match part {
            "x" | "X" | "*" => break,
            _ => match part.parse() {
                Ok(n) => parts.push(n),
                Err(_) => return false,
            },
        }
    }
    let given = parts.len().min(3);
    let mut bound = [0u64; 3];
    bound[..given].copy_from_slice(&parts[..given]);
    let ts = TS_VERSION;
    let same_prefix = |n: usize| ts[..n] == bound[..n];
    // A partial version stands for every version it prefixes, so `>5` means
    // above all of 5.x: from 6.0.0 on, and `<=5` below 6.0.0.
    let past_partial = || {
        let mut next = bound;
        if given > 0 {
            next[given - 1] += 1;
        }
        next
    };
    match op {
        _ if given == 0 => matches!(op, "" | "=" | ">=" | "<=" | "~" | "^"),
        "<" => ts < bound,
        "<=" if given < 3 => ts < past_partial(),
        "<=" => ts <= bound,
        ">" if given < 3 => ts >= past_partial(),
        ">" => ts > bound,
        ">=" => ts >= bound,
        // `~1.2` allows patch updates, `~1` minor ones.
        "~" => ts >= bound && same_prefix(given.clamp(1, 2)),
        // `^1.2` allows anything below the next major (or minor, for `^0.x`).
        "^" => ts >= bound && same_prefix(if bound[0] == 0 { 2 } else { 1 }),
        // A bare or `=` version matches every version it is a prefix of.
        _ => same_prefix(given),
    }
}

/// `path` itself when it is a TypeScript file, its substituted TypeScript file
/// when it is a JavaScript one, or with a `.d.ts` / `/index.d.ts` suffix,
/// whichever exists.
fn declaration_file(path: &Path) -> Option<PathBuf> {
    typescript_file(path).or_else(|| {
        [".d.ts", "/index.d.ts"]
            .into_iter()
            .find_map(|ext| existing(with_suffix(path, ext)))
    })
}

/// The declaration file a package's `subpath` (empty for its root) resolves
/// to, from its `package.json`.
pub(super) fn package_entry(pkg_dir: &Path, subpath: &str, mode: ImportMode) -> Option<PathBuf> {
    let raw = std::fs::read_to_string(pkg_dir.join("package.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&raw).ok()?;

    let in_package = |rel: &str| declaration_file(&pkg_dir.join(rel.trim_start_matches("./")));
    if subpath.is_empty() {
        if let Some(found) = types_from_exports(&json, pkg_dir, "", mode) {
            return Some(found);
        }
        // Without `typings`/`types`, TypeScript looks for the declaration next
        // to `main`; `typesVersions` remaps whichever entry it picks, and the
        // package-root index after it.
        let entry = ["typings", "types", "main"]
            .into_iter()
            .find_map(|k| json.get(k)?.as_str());
        let remapped = |rel: &str| {
            types_from_versions(&json, pkg_dir, rel.trim_start_matches("./"))
                .or_else(|| in_package(rel))
        };
        return entry.and_then(remapped).or_else(|| remapped("index.d.ts"));
    }
    types_from_exports(&json, pkg_dir, subpath, mode)
        .or_else(|| types_from_versions(&json, pkg_dir, subpath))
        .or_else(|| declaration_file(&pkg_dir.join(subpath)))
}
