//! `keyof typeof X`, where `X` is an enum.

use std::path::Path;

use serde_json::{Value, json};
use swc_ecma_ast::{TsEntityName, TsType, TsTypeQueryExpr};

use crate::symbols::{Symbol, enum_member_values};

use super::SchemaCtx;

impl SchemaCtx<'_> {
    /// `keyof typeof SomeEnum`: the enum's member names. Any other `keyof` is
    /// `None`: an object's `properties` leave out its index signatures, so its
    /// key set cannot be read off its schema.
    pub(super) fn keyof_schema(&self, file: &Path, operand: &TsType) -> Option<Value> {
        let TsType::TsTypeQuery(q) = operand else {
            return None;
        };
        let TsTypeQueryExpr::TsEntityName(TsEntityName::Ident(id)) = &q.expr_name else {
            return None;
        };
        let (_, Symbol::Enum(e)) = self.project.resolve(file, id.sym.as_ref())? else {
            return None;
        };
        let names: Vec<String> = enum_member_values(&e).into_iter().map(|(n, _)| n).collect();
        Some(if names.is_empty() {
            json!({ "not": {} })
        } else {
            json!({ "type": "string", "enum": names })
        })
    }
}
