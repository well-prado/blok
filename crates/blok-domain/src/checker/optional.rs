//! Which parts of its request a workflow takes as null (BLOK-346): the ones each read tests first
//! (`${request.body.key} != null` in the `if` in force). A workflow called as a step may then be
//! handed a value that may be null, as the run already takes it.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::expr::ConditionExpr;
use crate::guard::{add_null, proven_present};
use crate::schema::JsonSchema;

type Path = Vec<String>;

#[derive(Default)]
pub(super) struct Optional {
    /// Read where the conditions in force prove it is there.
    tested: BTreeSet<Path>,
    /// Read somewhere with no such proof: null would fail there.
    needed: BTreeSet<Path>,
}

impl Optional {
    /// Notes a read of `target` that null would fail, under the conditions `context`.
    pub(super) fn read(&mut self, target: &[String], context: &[ConditionExpr]) {
        if target.first().is_none_or(|root| root != "request") {
            return;
        }
        let proven: Vec<Path> = context.iter().flat_map(proven_present).collect();
        // `request` and its parts (`body`, `query`) are always there.
        for depth in 3..=target.len() {
            let part = target[..depth].to_vec();
            if proven.contains(&part) {
                self.tested.insert(part);
            } else {
                self.needed.insert(part);
            }
        }
    }

    /// Adds null to what `request` takes at each path that is tested wherever it is read.
    pub(super) fn apply(&self, request: &mut JsonSchema) {
        for path in self.tested.difference(&self.needed) {
            let mut fields = path.iter().skip(1);
            let found = fields.try_fold(&mut *request, |at, field| {
                at.properties.as_mut()?.get_mut(field)
            });
            let Some(part) = found else { continue };
            add_null(part);
            if let Some(allowed) = part.enum_values.as_mut()
                && !allowed.contains(&Value::Null)
            {
                allowed.push(Value::Null);
            }
        }
    }
}
