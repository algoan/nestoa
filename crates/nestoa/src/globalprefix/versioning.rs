//! URI versioning declared by `enableVersioning`.

use std::path::Path;

use swc_ecma_ast::{Expr, Lit, MemberExpr, MemberProp};

use super::options_object;
use crate::constval::object_value;
use crate::symbols::Project;

/// URI versioning: a version `1` adds a `<prefix>1` segment (`v1`) after the
/// global prefix.
#[derive(Debug)]
pub struct UriVersioning {
    pub prefix: String,
    /// The versions of a handler that declares none.
    pub default_versions: Vec<Version>,
}

/// One version a handler answers: a number, or `VERSION_NEUTRAL` (`None`),
/// which adds no segment.
pub type Version = Option<String>;

impl UriVersioning {
    /// The path segment for `version` (`v1`), empty for a neutral one.
    pub fn segment(&self, version: &Version) -> String {
        version
            .as_ref()
            .map(|v| format!("{}{v}", self.prefix))
            .unwrap_or_default()
    }
}

/// The versions a `@Version(...)` argument, a controller's `version` option
/// or `defaultVersion` names: a string, `VERSION_NEUTRAL`, or an array of
/// them.
pub fn versions(project: &Project, file: &Path, expr: &Expr) -> Option<Vec<Version>> {
    // `VERSION_NEUTRAL`, or through a namespace (`Nest.VERSION_NEUTRAL`).
    let neutral = |e: &Expr| {
        crate::constval::dotted_name(e)
            .is_some_and(|n| n.rsplit('.').next() == Some("VERSION_NEUTRAL"))
    };
    let one = |e: &Expr| {
        if neutral(e) {
            Some(None)
        } else {
            crate::constval::string(project, file, e).map(Some)
        }
    };
    match crate::constval::unwrap(expr) {
        Expr::Array(a) => a.elems.iter().map(|el| one(&el.as_ref()?.expr)).collect(),
        // `const VERSIONS = ['1', '2']`, evaluated where it is declared.
        e @ Expr::Ident(i) if !neutral(e) => {
            let (decl_file, c) = project.resolve_const(file, &i.sym)?;
            match crate::constval::unwrap(c.init()) {
                init @ Expr::Array(_) => versions(project, &decl_file, init),
                _ => one(expr).map(|v| vec![v]),
            }
        }
        e => one(e).map(|v| vec![v]),
    }
}

/// Whether `expr` is `false`, written inline or held in a constant.
fn is_false(project: &Project, file: &Path, expr: &Expr) -> bool {
    match crate::constval::unwrap(expr) {
        Expr::Lit(Lit::Bool(b)) => !b.value,
        Expr::Ident(i) => project
            .resolve_const(file, &i.sym)
            .is_some_and(|(decl_file, c)| is_false(project, &decl_file, c.init())),
        _ => false,
    }
}

/// `value`, or a warning that `enableVersioning`'s options can't be read.
fn unreadable<T>(value: Option<T>) -> Option<T> {
    if value.is_none() {
        crate::diag::warn("cannot evaluate enableVersioning's options; paths are left unversioned");
    }
    value
}

/// The URI versioning `enableVersioning(args)`, written in `file`, enables:
/// `None` for another type (URI is the default).
pub(super) fn uri_versioning(
    project: &Project,
    file: &Path,
    args: &[Expr],
) -> Option<UriVersioning> {
    let mut versioning = UriVersioning {
        prefix: "v".to_string(),
        default_versions: vec![None],
    };
    // Options that can't be read, or a `type` that isn't plainly
    // `VersioningType.URI`, can't be told apart from header versioning,
    // which leaves paths alone.
    let Some(arg) = args.first() else {
        return Some(versioning);
    };
    let mut holder = None;
    let (file, options) = unreadable(options_object(project, file, arg, &mut holder))?;
    let file = file.as_path();
    match object_value(options, "type")
        .as_ref()
        .map(crate::constval::unwrap)
    {
        None => {}
        Some(Expr::Member(MemberExpr {
            prop: MemberProp::Ident(kind),
            ..
        })) if kind.sym == "URI" => {}
        // Another versioning type: paths are left alone.
        Some(Expr::Member(MemberExpr {
            prop: MemberProp::Ident(_),
            ..
        })) => return None,
        Some(_) => return unreadable(None),
    }
    // A `prefix` or `defaultVersion` that can't be read would put routes on
    // a path the app doesn't serve: leave paths unversioned instead.
    match object_value(options, "prefix") {
        Some(e) if is_false(project, file, &e) => versioning.prefix.clear(),
        Some(e) => versioning.prefix = unreadable(crate::constval::string(project, file, &e))?,
        None => {}
    }
    if let Some(e) = object_value(options, "defaultVersion") {
        versioning.default_versions = unreadable(versions(project, file, &e))?;
    }
    Some(versioning)
}
