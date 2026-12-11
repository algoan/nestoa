//! Reading the paths, names, statuses and options of route decorators.

use std::path::{Path, PathBuf};

use serde_json::Value;
use swc_common::Spanned;
use swc_ecma_ast::{Callee, Class, Decorator, Expr, Lit, Param, TsEntityName};

use crate::constval::object_value;
use crate::errors;
use crate::globalprefix::{Version, versions};
use crate::interceptors::interceptor_class_names;
use crate::schema::decorator_name;

use super::Extractor;

impl<'a> Extractor<'a> {
    /// The controller's base path(s), or `None` if the class is not a
    /// `@Controller` or its path can't be evaluated. A bare `@Controller()`
    /// yields a single empty path; `@Controller(['a', 'b'])` mounts the
    /// controller at each.
    pub(super) fn controller_base_paths(
        &self,
        file: &Path,
        name: &str,
        class: &Class,
    ) -> Option<Vec<String>> {
        let d = class
            .decorators
            .iter()
            .find(|d| decorator_name(d) == "Controller")?;
        let paths = self.decorator_paths(file, d, name)?;
        Some(if paths.is_empty() {
            vec![String::new()]
        } else {
            paths
        })
    }

    /// The versions the `key` option of a `@<decorator>({ ... })` names.
    /// `None` when the option is absent, `Some(None)` when it can't be read.
    pub(super) fn decorator_option(
        &self,
        file: &Path,
        decorators: &[Decorator],
        decorator: &str,
        key: &str,
    ) -> Option<Option<Vec<Version>>> {
        let d = decorators.iter().find(|d| decorator_name(d) == decorator)?;
        let mut holder = None;
        let (decl_file, o) =
            crate::globalprefix::options_object(self.project, file, first_arg(d)?, &mut holder)?;
        Some(versions(self.project, &decl_file, &object_value(o, key)?))
    }

    /// The path(s) a `@Controller`/verb decorator's first argument names: a
    /// string, an array, an expression `constval` evaluates (`ROUTES.LIST`,
    /// `` `${BASE}/x` ``), or the object form's `path`. `None`, with a
    /// warning, when the path can't be evaluated: the routes are left out
    /// rather than mounted on the wrong path.
    pub(super) fn decorator_paths(
        &self,
        file: &Path,
        d: &Decorator,
        owner: &str,
    ) -> Option<Vec<String>> {
        let Expr::Call(call) = &*d.expr else {
            return Some(Vec::new());
        };
        let Some(arg) = call.args.first() else {
            return Some(Vec::new());
        };
        // The object form, inline or held in a constant (`@Controller(OPTIONS)`),
        // has its `path` evaluated where the object is written.
        let mut holder = None;
        let (eval_file, path_option): (PathBuf, Expr);
        let expr =
            match crate::globalprefix::options_object(self.project, file, &arg.expr, &mut holder) {
                Some((decl_file, o)) => match object_value(o, "path") {
                    Some(path) => {
                        (eval_file, path_option) = (decl_file, path);
                        &path_option
                    }
                    None => return Some(Vec::new()),
                },
                None => {
                    eval_file = file.to_path_buf();
                    crate::constval::unwrap(&arg.expr)
                }
            };
        let paths = crate::constval::strings(self.project, &eval_file, expr);
        if paths.is_none() {
            let text = self
                .project
                .files
                .get(&eval_file)
                .and_then(|f| f.text(expr.span()));
            crate::diag::warn(format!(
                "{owner}: cannot evaluate the path {}; its routes are left out",
                text.as_deref().unwrap_or("argument")
            ));
        }
        paths
    }

    /// The property a `@Query`/`@Param`/`@Headers`/`@Body` decorator reads:
    /// `Ok(None)` for the whole object (no argument, or only pipes),
    /// `Err(source text)` for a name that can't be evaluated.
    pub(super) fn param_name(&self, file: &Path, d: &Decorator) -> Result<Option<String>, String> {
        let Some(arg) = first_arg(d) else {
            return Ok(None);
        };
        // `@Body(undefined, ValidationPipe)`: pipes without a name.
        if matches!(crate::constval::unwrap(arg), Expr::Ident(i) if i.sym == "undefined") {
            return Ok(None);
        }
        if let Some(name) = crate::constval::string(self.project, file, arg) {
            return Ok(Some(name));
        }
        // A pipe given in place of the name: `@Query(new ValidationPipe())`.
        let pipe = match crate::constval::unwrap(arg) {
            Expr::New(_) => true,
            e @ (Expr::Ident(_) | Expr::Member(_)) => {
                class_name(e).is_some_and(|n| n.ends_with("Pipe"))
                    || crate::constval::dotted_name(e).is_some_and(|n| {
                        matches!(
                            self.project.resolve(file, &n),
                            Some((_, crate::symbols::Symbol::Class(_)))
                        )
                    })
            }
            _ => false,
        };
        if pipe {
            return Ok(None);
        }
        Err(self
            .project
            .files
            .get(file)
            .and_then(|f| f.text(arg.span()))
            .unwrap_or_else(|| "argument".to_string()))
    }

    /// The status a `@HttpCode` or `@Redirect` argument names: a number, a
    /// numeric constant, possibly imported, or an enum member.
    pub(super) fn status_value(&self, file: &Path, e: &Expr) -> Option<u16> {
        if let Some(crate::symbols::EnumValue::Num(n)) =
            crate::constval::value(self.project, file, e)
        {
            return Some(n as u16);
        }
        let Expr::Member(m) = crate::constval::unwrap(e) else {
            return None;
        };
        match (m.obj.as_ref(), &m.prop) {
            (Expr::Ident(obj), swc_ecma_ast::MemberProp::Ident(prop)) => {
                self.member_status(file, &obj.sym, &prop.sym)
            }
            _ => None,
        }
    }

    /// The status named by `@HttpCode(<Enum>.<MEMBER>)`: a member of an enum
    /// in the symbol table, or of NestJS's `HttpStatus`, whose declarations are
    /// not parsed unless `@nestjs/common` is in `resolvePackages`.
    fn member_status(&self, file: &Path, enum_name: &str, member: &str) -> Option<u16> {
        if let Some(v) = self
            .project
            .resolve_enum_member_number(file, enum_name, member)
        {
            return Some(v as u16);
        }
        let binding = self.project.symbols.get(file)?.imports.get(enum_name)?;
        if binding.specifier == "@nestjs/common"
            && binding.imported.as_deref() == Some("HttpStatus")
        {
            errors::nest_http_status(member)
        } else {
            None
        }
    }
}

/// `A` or `ns.A`.
pub(super) fn entity_name(name: &TsEntityName) -> String {
    match name {
        TsEntityName::Ident(i) => i.sym.to_string(),
        TsEntityName::TsQualifiedName(q) => format!("{}.{}", entity_name(&q.left), q.right.sym),
    }
}

pub(super) fn class_name(expr: &Expr) -> Option<String> {
    crate::constval::dotted_name(expr).map(|n| n.rsplit('.').next().unwrap_or_default().to_string())
}

/// A literal's JSON value.
pub(super) fn literal_json(expr: &Expr) -> Option<Value> {
    match expr {
        Expr::Lit(Lit::Str(s)) => Some(Value::String(s.value.to_string_lossy().into_owned())),
        Expr::Lit(Lit::Num(n)) => Some(crate::schema::number_json(n.value)),
        Expr::Lit(Lit::Bool(b)) => Some(Value::Bool(b.value)),
        Expr::Unary(u) if u.op == swc_ecma_ast::UnaryOp::Minus => match literal_json(&u.arg)? {
            Value::Number(n) => Some(crate::schema::number_json(-n.as_f64()?)),
            _ => None,
        },
        _ => None,
    }
}

/// Collect interceptor class names from any `@UseInterceptors(...)` decorators
/// in the given list, in source order.
pub(super) fn collect_interceptors(decorators: &[swc_ecma_ast::Decorator]) -> Vec<String> {
    let mut names = Vec::new();
    for d in decorators {
        if decorator_name(d) == "UseInterceptors" {
            names.extend(interceptor_class_names(d));
        }
    }
    names
}

/// A decorator call's first argument.
pub(crate) fn first_arg(d: &Decorator) -> Option<&Expr> {
    let Expr::Call(call) = &*d.expr else {
        return None;
    };
    Some(&call.args.first()?.expr)
}

/// A decorator call's argument at `index`.
pub(super) fn nth_arg(d: &Decorator, index: usize) -> Option<&Expr> {
    let Expr::Call(call) = &*d.expr else {
        return None;
    };
    Some(&call.args.get(index)?.expr)
}

/// Whether any decorator in `decorators` has one of the given names.
pub(super) fn has_any_decorator(decorators: &[Decorator], names: &[String]) -> bool {
    decorators
        .iter()
        .any(|d| names.iter().any(|n| decorator_name(d) == *n))
}

/// Whether a `@UseGuards(...)` decorator lists one of the given guard class
/// names (e.g. `AuthGuard`). Guards may be written as a bare identifier, a
/// `new Guard()`, or a `Guard(...)` factory call.
pub(super) fn has_use_guards(decorators: &[Decorator], guards: &[String]) -> bool {
    for d in decorators {
        if decorator_name(d) == "UseGuards"
            && let Expr::Call(call) = &*d.expr
        {
            let mut names = Vec::new();
            for arg in &call.args {
                collect_class_idents(&arg.expr, &mut names);
            }
            if names.iter().any(|n| guards.contains(n)) {
                return true;
            }
        }
    }
    false
}

/// Pipe class names applied to a parameter's decorators (`@Param('id', new
/// ParseObjectIdPipe())` → `["ParseObjectIdPipe"]`). The field-name selector
/// (a string/number literal) contributes nothing.
pub(super) fn param_pipe_names(p: &Param) -> Vec<String> {
    let mut out = Vec::new();
    for d in &p.decorators {
        if let Expr::Call(call) = &*d.expr {
            for arg in &call.args {
                collect_class_idents(&arg.expr, &mut out);
            }
        }
    }
    out
}

/// Push the class-name identifier(s) referenced by `expr` — a bare `Ident`, a
/// `new X()`, or an `X(...)` call — onto `out`. Literals and other expressions
/// contribute nothing.
fn collect_class_idents(expr: &Expr, out: &mut Vec<String>) {
    match expr {
        Expr::Ident(i) => out.push(i.sym.to_string()),
        Expr::New(n) => {
            if let Expr::Ident(i) = &*n.callee {
                out.push(i.sym.to_string());
            }
        }
        Expr::Call(c) => {
            if let Callee::Expr(e) = &c.callee
                && let Expr::Ident(i) = &**e
            {
                out.push(i.sym.to_string());
            }
        }
        _ => {}
    }
}
