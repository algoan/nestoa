use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use globset::{Glob, GlobSetBuilder};

pub fn discover_files(
    root: &Path,
    includes: &[String],
    excludes: &[String],
) -> Result<Vec<PathBuf>> {
    let mut exclude = GlobSetBuilder::new();
    // `dir/**` excludes everything under a directory matching `dir`, so the
    // walk skips those directories instead of listing node_modules or dist.
    let mut excluded_dirs = GlobSetBuilder::new();
    for pat in excludes {
        exclude.add(Glob::new(pat)?);
        if let Some(dir) = pat.strip_suffix("/**") {
            excluded_dirs.add(Glob::new(dir)?);
        }
    }
    let exclude = exclude.build()?;
    let excluded_dirs = excluded_dirs.build()?;

    let root = &root
        .canonicalize()
        .with_context(|| format!("resolving {}", root.display()))?;
    let mut out = Vec::new();
    for inc in includes {
        let start = root.join(inc);
        if !start.exists() {
            if inc.contains(['*', '?', '[', '{']) {
                crate::diag::warn(format!(
                    "include entry {inc:?} is a glob; include takes paths, use exclude to filter"
                ));
            } else {
                crate::diag::warn(format!("include path {} does not exist", start.display()));
            }
            continue;
        }
        // Globs match the path as written, relative to the project, so a
        // `dist` or `node_modules` above the project never excludes it, and
        // a symlinked or `..` include is matched where it appears in the
        // project (`src/linked/…`, `../libs/dto/…`). Only kept files are
        // canonicalized.
        if start.is_file() {
            push_if_ts(&start, root, &exclude, &mut out);
            continue;
        }
        for entry in walker(&start)
            .into_iter()
            .filter_entry(|e| !(e.file_type().is_dir() && is_match(&excluded_dirs, e.path(), root)))
            .filter_map(|e| e.inspect_err(|e| crate::diag::warn(e)).ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            push_if_ts(entry.path(), root, &exclude, &mut out);
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// walkdir keeps one stream per directory level open (two when following
/// links) unless bounded, so a deep tree could exhaust the descriptor limit.
const MAX_OPEN_DESCRIPTORS: usize = 32;

fn walker(start: &Path) -> walkdir::WalkDir {
    walkdir::WalkDir::new(start)
        .follow_links(true)
        .max_open(MAX_OPEN_DESCRIPTORS)
}

fn push_if_ts(path: &Path, root: &Path, exclude: &globset::GlobSet, out: &mut Vec<PathBuf>) {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return;
    };
    if !matches!(ext, "ts" | "tsx" | "mts" | "cts") {
        return;
    }
    if !is_match(exclude, path, root) {
        // The resolver keys modules by canonical path; a symlinked file is
        // kept under its target.
        out.push(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    }
}

/// Whether `path`, relative to `base`, matches `globs`.
fn is_match(globs: &globset::GlobSet, path: &Path, base: &Path) -> bool {
    globs.is_match(path.strip_prefix(base).unwrap_or(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_directories_are_skipped() {
        let root = std::env::temp_dir().join(format!("nestoa-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for rel in [
            "src/app.ts",
            "src/node_modules/pkg/index.d.ts",
            "src/feature/dist/out.ts",
            "src/feature/distance.ts",
            "src/feature/feature.spec.ts",
        ] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let root = root.canonicalize().unwrap();
        let excludes = ["**/node_modules/**", "**/dist/**", "**/*.spec.ts"].map(String::from);
        let found = discover_files(&root, &["src".to_string()], &excludes).unwrap();
        let rel: Vec<_> = found
            .iter()
            .map(|p| p.strip_prefix(&root).unwrap())
            .collect();
        assert_eq!(
            rel,
            [
                Path::new("src/app.ts"),
                Path::new("src/feature/distance.ts")
            ]
        );
    }

    #[test]
    fn paths_are_canonical_and_matched_below_the_project() {
        let top = std::env::temp_dir().join(format!("nestoa-discover-dist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&top);
        for rel in [
            "dist/svc/src/app.ts",
            "dist/svc/src/app.spec.ts",
            "dist/libs/dto/user.ts",
            "dist/shared/linked.ts",
            "dist/outside/keep.ts",
            "dist/outside/generated/gen.ts",
        ] {
            let path = top.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let top = top.canonicalize().unwrap();
        let mut includes = vec!["src".to_string(), "../libs/dto".to_string()];
        let mut expected = vec![
            top.join("dist/libs/dto/user.ts"),
            top.join("dist/svc/src/app.ts"),
        ];
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(top.join("dist/shared"), top.join("dist/svc/src/shared")).unwrap();
            symlink(top.join("dist/outside"), top.join("dist/svc/linked")).unwrap();
            includes.push("linked".into());
            expected.push(top.join("dist/shared/linked.ts"));
            expected.push(top.join("dist/outside/keep.ts"));
            expected.sort();
        }
        let excludes = ["**/dist/**", "**/*.spec.ts", "linked/generated/**"].map(String::from);
        let found = discover_files(&top.join("dist/svc"), &includes, &excludes).unwrap();
        assert_eq!(found, expected);
    }

    #[cfg(unix)]
    #[test]
    fn deep_trees_keep_a_bounded_number_of_descriptors() {
        // `/dev/fd` lists the descriptors of the whole process, so the walk is
        // measured in a child running this test alone, away from parallel tests.
        const CHILD: &str = "NESTOA_DISCOVER_DESCRIPTORS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "discover::tests::deep_trees_keep_a_bounded_number_of_descriptors",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("1 passed"),
                "{stdout}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        let root =
            std::env::temp_dir().join(format!("nestoa-discover-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let leaf = (0..100)
            .fold(PathBuf::from("src"), |dir, _| dir.join("d"))
            .join("leaf.ts");
        std::fs::create_dir_all(root.join(&leaf).parent().unwrap()).unwrap();
        std::fs::write(root.join(&leaf), "").unwrap();
        let root = root.canonicalize().unwrap();

        let open_descriptors = || std::fs::read_dir("/dev/fd").unwrap().count();
        let before = open_descriptors();
        let mut peak = before;
        for entry in walker(&root.join("src")) {
            entry.unwrap();
            peak = peak.max(open_descriptors());
        }
        // walkdir may open one more descriptor to resolve a link.
        assert!(
            peak - before <= MAX_OPEN_DESCRIPTORS + 1,
            "{} descriptors open during the walk",
            peak - before
        );

        let found = discover_files(&root, &["src".to_string()], &[]).unwrap();
        assert_eq!(found, [root.join(leaf)]);
    }

    #[test]
    fn missing_and_glob_include_entries_warn() {
        crate::diag::take_warnings();
        let root = std::env::temp_dir();
        let found = discover_files(&root, &["nestoa-absent".into(), "src/**".into()], &[]).unwrap();
        assert!(found.is_empty());
        let warnings = crate::diag::take_warnings();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("does not exist"), "{warnings:?}");
        assert!(warnings[1].contains("is a glob"), "{warnings:?}");
    }
}
