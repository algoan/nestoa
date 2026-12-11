//! What a handler body throws, sends and returns.

use swc_ecma_ast::{Expr, Function};
use swc_ecma_visit::{Visit, VisitWith};

use crate::constval::object_value;
use crate::errors;
use crate::schema::decorator_name;

use super::decorators::first_arg;

/// HTTP status codes thrown directly in a handler body via `throw new
/// <HttpException>(...)`, mapped through `errors::exception_status`. The whole
/// function body is scanned (including nested blocks and closures), so a throw
/// guarded by an `if` is still surfaced; only the handler's own body is read —
/// calls into services are not followed. Sorted and de-duplicated.
pub(super) fn scanned_throw_statuses(func: &Function) -> Vec<u16> {
    let mut finder = ThrowFinder { codes: Vec::new() };
    func.visit_with(&mut finder);
    finder.codes.sort_unstable();
    finder.codes.dedup();
    finder.codes
}

/// Whether a handler injects the library response without `passthrough`, so
/// NestJS ignores the value it returns.
pub(super) fn sends_its_own_response(func: &Function) -> bool {
    func.params.iter().flat_map(|p| &p.decorators).any(|d| {
        matches!(decorator_name(d).as_str(), "Res" | "Response")
            && !first_arg(d).is_some_and(|arg| {
                matches!(crate::constval::unwrap(arg), Expr::Object(o)
                    if matches!(object_value(o, "passthrough"),
                        Some(Expr::Lit(swc_ecma_ast::Lit::Bool(b))) if b.value))
            })
    })
}

/// Whether a handler's own body has a `return` with a value; returns in
/// nested functions and classes are theirs.
pub(super) fn returns_a_value(func: &Function) -> bool {
    let mut finder = ValueReturnFinder { found: false };
    func.body.visit_with(&mut finder);
    finder.found
}

struct ValueReturnFinder {
    found: bool,
}

impl Visit for ValueReturnFinder {
    fn visit_return_stmt(&mut self, n: &swc_ecma_ast::ReturnStmt) {
        self.found |= n.arg.as_deref().is_some_and(|arg| {
            let arg = crate::constval::unwrap(arg);
            !matches!(arg, Expr::Ident(i) if i.sym == "undefined")
                && !matches!(arg, Expr::Unary(u) if u.op == swc_ecma_ast::UnaryOp::Void)
        });
    }
    fn visit_function(&mut self, _: &Function) {}
    fn visit_arrow_expr(&mut self, _: &swc_ecma_ast::ArrowExpr) {}
    fn visit_class(&mut self, _: &swc_ecma_ast::Class) {}
    fn visit_getter_prop(&mut self, _: &swc_ecma_ast::GetterProp) {}
}

struct ThrowFinder {
    codes: Vec<u16>,
}

impl Visit for ThrowFinder {
    fn visit_throw_stmt(&mut self, n: &swc_ecma_ast::ThrowStmt) {
        if let Expr::New(new) = n.arg.as_ref()
            && let Expr::Ident(i) = new.callee.as_ref()
            && let Some(code) = errors::exception_status(i.sym.as_ref())
        {
            self.codes.push(code);
        }
        n.visit_children_with(self);
    }
}
