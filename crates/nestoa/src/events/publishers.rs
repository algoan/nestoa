//! The configured publish calls in the members of any class, which send.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Value, json};
use swc_common::Spanned;
use swc_ecma_ast::{CallExpr, Callee, Class, ClassMember, Expr, Lit, MemberProp, PropOrSpread};
use swc_ecma_visit::VisitWith;

use super::consumers::object_pattern;
use super::infer::{defined_type_name, reads_any};
use super::members::generic_fields;
use super::object::{keys_known, object_member};
use super::scope::{MemberScan, Scope};
use super::{
    Action, Declared, EventExtractor, EventOperation, class_chain, class_fields, class_methods,
};
use crate::config::Publisher;
use crate::routes::{prop_name_text, strip_suffix_ci};

impl<'a> EventExtractor<'a> {
    /// The configured publish calls in the members of a class.
    pub(super) fn publishers(
        &mut self,
        file: &Path,
        class_name: &str,
        class: &Class,
        out: &mut Vec<EventOperation>,
    ) {
        if self.asyncapi.publishers.is_empty() {
            return;
        }
        let chain = class_chain(self.project, file, class);
        let fields = class_fields(&chain);
        let methods = class_methods(&chain);
        let generic_fields = generic_fields(&chain);
        let tag = strip_suffix_ci(class_name, "Controller").to_string();
        for member in &class.body {
            let mut scan = MemberScan::default();
            class.type_params.visit_with(&mut scan);
            let (name, documented) = match member {
                ClassMember::Method(m) => {
                    m.function.type_params.visit_with(&mut scan);
                    m.function.params.visit_with(&mut scan);
                    m.function.body.visit_with(&mut scan);
                    (prop_name_text(&m.key), true)
                }
                ClassMember::PrivateMethod(m) => {
                    m.function.type_params.visit_with(&mut scan);
                    m.function.params.visit_with(&mut scan);
                    m.function.body.visit_with(&mut scan);
                    (format!("#{}", m.key.name), true)
                }
                ClassMember::ClassProp(p) => {
                    p.value.visit_with(&mut scan);
                    (prop_name_text(&p.key), false)
                }
                ClassMember::PrivateProp(p) => {
                    p.value.visit_with(&mut scan);
                    (format!("#{}", p.key.name), false)
                }
                ClassMember::Constructor(c) => {
                    c.params.visit_with(&mut scan);
                    c.body.visit_with(&mut scan);
                    ("constructor".to_string(), true)
                }
                ClassMember::StaticBlock(b) => {
                    b.body.visit_with(&mut scan);
                    ("static".to_string(), false)
                }
                _ => continue,
            };
            let handler = format!("{class_name}.{name}");
            if scan.calls.is_empty() {
                continue;
            }
            let doc = documented
                .then(|| self.project.files.get(file))
                .flatten()
                .and_then(|f| f.docs.jsdoc(member.span().lo))
                .unwrap_or_default();
            let scope = Scope {
                locals: &scan.bindings,
                fields: &fields,
                methods: &methods,
                types: &scan.types,
                generic_fields: &generic_fields,
            };
            for call in &scan.calls {
                let Some(publisher) = self.publisher_of(call, &fields) else {
                    continue;
                };
                let Some(arg) = call.args.get(publisher.channel) else {
                    continue;
                };
                let Some(channel) = (!reads_any(&arg.expr, scope.locals))
                    .then(|| {
                        object_pattern(self.project, file, &arg.expr, 0)
                            .or_else(|| crate::constval::string(self.project, file, &arg.expr))
                    })
                    .flatten()
                else {
                    crate::diag::warn(format!(
                        "{handler}: cannot evaluate the channel of a `{}` call; it is left out",
                        publisher.method
                    ));
                    continue;
                };
                let payload = self.publisher_payload(file, call, publisher, &scope);
                out.push(EventOperation {
                    action: Action::Send,
                    channel,
                    payload,
                    handler: handler.clone(),
                    file: file.to_path_buf(),
                    tag: tag.clone(),
                    summary: doc.summary.clone(),
                    description: doc.description.clone(),
                });
            }
        }
    }

    /// The publisher a call matches: `<receiver>.<method>(…)`, the receiver
    /// being a `this.<field>` declared with one of its `receiverTypes`.
    fn publisher_of(
        &self,
        call: &CallExpr,
        fields: &HashMap<String, Declared>,
    ) -> Option<&'a Publisher> {
        let Callee::Expr(callee) = &call.callee else {
            return None;
        };
        let member = as_member(callee)?;
        let MemberProp::Ident(method) = &member.prop else {
            return None;
        };
        let receiver_type = || {
            let field = as_member(&member.obj)?;
            if !matches!(&*field.obj, Expr::This(_)) {
                return None;
            }
            let MemberProp::Ident(name) = &field.prop else {
                return None;
            };
            let (_, ty) = fields.get(name.sym.as_ref())?.as_ref()?;
            defined_type_name(ty)
        };
        self.asyncapi.publishers.iter().find(|p| {
            p.method == method.sym.as_ref()
                && (p.receiver_types.is_empty()
                    || receiver_type().is_some_and(|t| p.receiver_types.contains(&t)))
        })
    }

    /// The call's payload type argument, else the type of its payload
    /// argument (or of `payloadProperty` in it).
    fn publisher_payload(
        &mut self,
        file: &Path,
        call: &CallExpr,
        publisher: &Publisher,
        scope: &Scope,
    ) -> Value {
        if let Some(ty) = publisher
            .type_argument
            .and_then(|i| call.type_args.as_ref()?.params.get(i))
        {
            return self.type_schema(file, ty, true);
        }
        // A spread argument supplies positions that are not known.
        if call
            .args
            .iter()
            .take(publisher.payload + 1)
            .any(|a| a.spread.is_some())
        {
            return json!({ "x-unresolved": "...arguments" });
        }
        let Some(arg) = call.args.get(publisher.payload) else {
            return Value::Null;
        };
        let expr = match &publisher.payload_property {
            None => (*arg.expr).clone(),
            Some(key) => match crate::constval::unwrap(&arg.expr) {
                // A spread or an unknown key may supply or override the property.
                Expr::Object(o)
                    if o.props.iter().any(|p| matches!(p, PropOrSpread::Spread(_)))
                        || !keys_known(self.project, file, o, scope.locals) =>
                {
                    return self.unresolved_expr(file, &arg.expr);
                }
                Expr::Object(o) => match object_member(self.project, file, o, key, scope.locals) {
                    Some(e) => e,
                    None => return Value::Null,
                },
                other => return self.unresolved_expr(file, other),
            },
        };
        self.expr_schema(file, &expr, scope, 0, true)
    }
}

/// The property `.b` or `['b']` names.
pub(super) fn member_key(prop: &MemberProp) -> Option<String> {
    match prop {
        MemberProp::Ident(i) => Some(i.sym.to_string()),
        MemberProp::Computed(c) => match crate::constval::unwrap(&c.expr) {
            Expr::Lit(Lit::Str(s)) => Some(s.value.to_string_lossy().into_owned()),
            _ => None,
        },
        MemberProp::PrivateName(_) => None,
    }
}

/// `a.b`, or `a?.b`.
fn as_member(expr: &Expr) -> Option<&swc_ecma_ast::MemberExpr> {
    let mut expr = crate::constval::unwrap(expr);
    while let Expr::TsNonNull(n) = expr {
        expr = crate::constval::unwrap(&n.expr);
    }
    match expr {
        Expr::Member(m) => Some(m),
        Expr::OptChain(o) => match &*o.base {
            swc_ecma_ast::OptChainBase::Member(m) => Some(m),
            swc_ecma_ast::OptChainBase::Call(_) => None,
        },
        _ => None,
    }
}
