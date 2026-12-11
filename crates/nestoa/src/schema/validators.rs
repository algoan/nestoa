//! Schema constraints set by `class-validator` decorators.

use std::path::Path;

use serde_json::{Value, json};
use swc_ecma_ast::{Expr, Lit};

use crate::symbols::EnumValue;

use super::SchemaCtx;
use super::names::number_json;

impl<'a> SchemaCtx<'a> {
    /// The schema keywords a class-validator decorator (`@MaxLength(100)`,
    /// `@IsInt()`, …) sets, and whether its `{ each: true }` option moves them
    /// onto the elements of an array. `None` for a decorator not imported from
    /// `class-validator`, one without a JSON Schema equivalent, or one whose
    /// arguments cannot be evaluated.
    pub(super) fn class_validator_constraints(
        &self,
        file: &Path,
        d: &swc_ecma_ast::Decorator,
    ) -> Option<(Vec<Constraint>, bool)> {
        let Expr::Call(call) = &*d.expr else {
            return None;
        };
        let swc_ecma_ast::Callee::Expr(callee) = &call.callee else {
            return None;
        };
        let (package, name) = match &**callee {
            Expr::Ident(id) => self.project.import_origin(file, id.sym.as_ref())?,
            Expr::Member(m) => {
                let (Expr::Ident(ns), swc_ecma_ast::MemberProp::Ident(prop)) =
                    (m.obj.as_ref(), &m.prop)
                else {
                    return None;
                };
                self.project
                    .namespace_member_origin(file, ns.sym.as_ref(), prop.sym.as_ref())?
            }
            _ => return None,
        };
        if package != "class-validator" {
            return None;
        }
        let args: Vec<&Expr> = call
            .args
            .iter()
            .map(|a| a.spread.is_none().then_some(&*a.expr))
            .collect::<Option<_>>()?;
        let number = |i: usize| match crate::constval::value(self.project, file, args.get(i)?)? {
            EnumValue::Num(n) if n.is_finite() => Some(n),
            _ => None,
        };
        // A length or a count: a non-negative integer.
        let count = |i: usize| {
            number(i)
                .filter(|n| *n >= 0.0 && n.fract() == 0.0)
                .map(number_json)
        };
        let bound = |i: usize| number(i).map(number_json);
        let constraints = match name.as_str() {
            "IsInt" => vec![Constraint::new(NUMERIC, "type", json!("integer"))],
            "Min" => vec![Constraint::new(NUMERIC, "minimum", bound(0)?)],
            "Max" => vec![Constraint::new(NUMERIC, "maximum", bound(0)?)],
            "IsPositive" => vec![Constraint::new(NUMERIC, "exclusiveMinimum", json!(0))],
            "IsNegative" => vec![Constraint::new(NUMERIC, "exclusiveMaximum", json!(0))],
            "MinLength" => vec![Constraint::new(STRING, "minLength", count(0)?)],
            "MaxLength" => vec![Constraint::new(STRING, "maxLength", count(0)?)],
            "Length" => {
                let mut out = vec![Constraint::new(STRING, "minLength", count(0)?)];
                // `Length(min, max?)`: the second argument may be the options.
                if let Some(max) = count(1) {
                    out.push(Constraint::new(STRING, "maxLength", max));
                }
                out
            }
            "ArrayMinSize" => vec![Constraint::new(ARRAY, "minItems", count(0)?)],
            "ArrayMaxSize" => vec![Constraint::new(ARRAY, "maxItems", count(0)?)],
            "ArrayNotEmpty" => vec![Constraint::new(ARRAY, "minItems", json!(1))],
            "IsEmail" => vec![Constraint::new(STRING, "format", json!("email"))],
            "IsUrl" => vec![Constraint::new(STRING, "format", json!("uri"))],
            "IsUUID" => vec![Constraint::new(STRING, "format", json!("uuid"))],
            "IsDateString" => vec![Constraint::new(STRING, "format", json!("date-time"))],
            "Matches" => vec![Constraint::new(
                STRING,
                "pattern",
                Value::String(self.matches_pattern(file, &args)?),
            )],
            _ => return None,
        };
        let each = args.last().is_some_and(|last| {
            let mut holder = None;
            crate::globalprefix::options_object(self.project, file, last, &mut holder).is_some_and(
                |(decl_file, o)| {
                    crate::constval::object_value(o, "each")
                        .and_then(|v| crate::constval::boolean(self.project, &decl_file, &v))
                        == Some(true)
                },
            )
        });
        Some((constraints, each))
    }

    /// The JSON Schema `pattern` of `@Matches(/re/)` or `@Matches('re', 'flags')`.
    /// A flag that changes what the expression matches (`i`, `m`, `s`) has no
    /// `pattern` spelling, so such a pattern is not lowered.
    fn matches_pattern(&self, file: &Path, args: &[&Expr]) -> Option<String> {
        let (source, flags) = match crate::constval::unwrap(args.first()?) {
            Expr::Lit(Lit::Regex(r)) => (r.exp.to_string(), r.flags.to_string()),
            first => {
                let source = crate::constval::string(self.project, file, first)?;
                let flags = args
                    .get(1)
                    .and_then(|e| crate::constval::string(self.project, file, e))
                    .unwrap_or_default();
                (source, flags)
            }
        };
        flags
            .chars()
            .all(|f| matches!(f, 'g' | 'u' | 'd' | 'y'))
            .then_some(source)
    }
}

const NUMERIC: &[&str] = &["number", "integer"];

const STRING: &[&str] = &["string"];

const ARRAY: &[&str] = &["array"];

/// A schema keyword a validation decorator sets, on a schema whose `type` is
/// one of `types`: `@MaxLength(5)` says nothing about a number.
pub(super) struct Constraint {
    types: &'static [&'static str],
    keyword: &'static str,
    value: Value,
}

impl Constraint {
    fn new(types: &'static [&'static str], keyword: &'static str, value: Value) -> Self {
        Self {
            types,
            keyword,
            value,
        }
    }
}

/// Set `c` on `schema`, on each branch of a union (`T | null`) when it is
/// one, and on the elements of an array when `each` is set. A `$ref` is left
/// alone: the component it names is shared by every other use.
pub(super) fn constrain(schema: &mut Value, c: &Constraint, each: bool) {
    let Value::Object(m) = schema else {
        return;
    };
    for key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(branches)) = m.get_mut(key) {
            for branch in branches {
                constrain(branch, c, each);
            }
        }
    }
    let types: Vec<&str> = match m.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
        _ => return,
    };
    if each && types.contains(&"array") {
        if let Some(items) = m.get_mut("items") {
            constrain(items, c, false);
        }
        return;
    }
    if !types.iter().any(|t| c.types.contains(t)) {
        return;
    }
    match c.keyword {
        // `IsInt` narrows `number` to `integer`, keeping any other type.
        "type" => match m.get_mut("type") {
            Some(Value::Array(ts)) => ts
                .iter_mut()
                .filter(|t| *t == "number")
                .for_each(|t| *t = c.value.clone()),
            Some(t) => *t = c.value.clone(),
            None => {}
        },
        // The type's own format (`date-time` for a `Date`) stays.
        "format" if m.contains_key("format") => {}
        keyword => {
            m.insert(keyword.into(), c.value.clone());
        }
    }
}
