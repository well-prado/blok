//! What a workflow condition proves when it holds, for the static checker: which paths it shows
//! are there (not null), and whether one condition implies another (BLOK-141, 145, 151).

use serde_json::Value;

use crate::expr::{Condition, ConditionExpr, ConditionOp, ConditionRhs};

/// The `&&`-joined parts of a condition (the condition itself when it is not a conjunction).
fn conjuncts(expr: &ConditionExpr) -> Vec<&ConditionExpr> {
    match expr {
        ConditionExpr::All(items) => items.iter().flat_map(conjuncts).collect(),
        other => vec![other],
    }
}

/// The paths a condition proves are there (neither missing nor null) when it holds:
/// `${a.b} != null`, `${a.b} == 'x'`, `${a.b}` (true), `${a.b} > 1`, `!(${a.b} == null)`, each part
/// of an `&&`, and what every side of an `||` proves.
pub(crate) fn proven_present(expr: &ConditionExpr) -> Vec<Vec<String>> {
    match expr {
        ConditionExpr::Compare(_, cmp) => {
            let mut out = compare_proves(cmp);
            out.extend(first_row(cmp, true));
            out
        }
        ConditionExpr::Not(inner) => match inner.as_ref() {
            ConditionExpr::Compare(_, cmp)
                if cmp.op == Some(ConditionOp::Eq)
                    && cmp.right == Some(ConditionRhs::Value(Value::Null)) =>
            {
                vec![cmp.left.clone()]
            }
            ConditionExpr::Not(twice) => proven_present(twice),
            // `!(a || b)` is `!a && !b`.
            ConditionExpr::Any(items) => items
                .iter()
                .flat_map(|item| proven_present(&ConditionExpr::Not(Box::new(item.clone()))))
                .collect(),
            // `!(a && b)` is `!a || !b`: what every side proves.
            ConditionExpr::All(items) => {
                let mut sides = items
                    .iter()
                    .map(|item| proven_present(&ConditionExpr::Not(Box::new(item.clone()))));
                let first = sides.next().unwrap_or_default();
                sides.fold(first, |kept, side| {
                    kept.into_iter().filter(|p| side.contains(p)).collect()
                })
            }
            ConditionExpr::Compare(_, cmp) => first_row(cmp, false).into_iter().collect(),
        },
        ConditionExpr::All(items) => items.iter().flat_map(proven_present).collect(),
        ConditionExpr::Any(items) => {
            let mut sides = items.iter().map(proven_present);
            let first = sides.next().unwrap_or_default();
            sides.fold(first, |kept, side| {
                kept.into_iter().filter(|p| side.contains(p)).collect()
            })
        }
    }
}

/// A write answers its `rows` and how many they are: `${claim.rowsAffected} == 1` shows that
/// `${claim.rows.0}` is there, as does any comparison that zero would answer the other way.
fn first_row(cmp: &Condition, holds: bool) -> Option<Vec<String>> {
    let (last, step) = cmp.left.split_last()?;
    let Some(ConditionRhs::Value(Value::Number(than))) = &cmp.right else {
        return None;
    };
    let than = than.as_f64().filter(|_| last == "rowsAffected")?;
    let of_none = match cmp.op? {
        ConditionOp::Eq => than == 0.0,
        ConditionOp::Ne => than != 0.0,
        ConditionOp::Gt => 0.0 > than,
        ConditionOp::Gte => 0.0 >= than,
        ConditionOp::Lt => 0.0 < than,
        ConditionOp::Lte => 0.0 <= than,
    };
    let rows = ["rows", "0"].map(str::to_owned);
    (of_none != holds).then(|| step.iter().cloned().chain(rows).collect())
}

fn compare_proves(cmp: &Condition) -> Vec<Vec<String>> {
    let Some(op) = cmp.op else {
        return vec![cmp.left.clone()];
    };
    let mut out = Vec::new();
    match (op, cmp.right.as_ref()) {
        (ConditionOp::Ne, Some(ConditionRhs::Value(Value::Null))) => out.push(cmp.left.clone()),
        (ConditionOp::Eq, Some(ConditionRhs::Value(v))) if !v.is_null() => {
            out.push(cmp.left.clone());
        }
        (op, right) if op.is_ordered() => {
            out.push(cmp.left.clone());
            if let Some(ConditionRhs::Path(path)) = right {
                out.push(path.clone());
            }
        }
        _ => {}
    }
    out
}

/// The same condition, whatever its spacing.
fn same(a: &ConditionExpr, b: &ConditionExpr) -> bool {
    match (a, b) {
        (ConditionExpr::Compare(_, x), ConditionExpr::Compare(_, y)) => x == y,
        (ConditionExpr::Not(x), ConditionExpr::Not(y)) => same(x, y),
        (ConditionExpr::All(xs), ConditionExpr::All(ys))
        | (ConditionExpr::Any(xs), ConditionExpr::Any(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| same(x, y))
        }
        _ => false,
    }
}

/// Whether `facts` (conditions known to hold) imply `goal`: each part of `goal`'s `&&` is one of
/// the facts' parts, or a `!= null` test of a path the facts prove is there. Conservative: anything it cannot see is not implied.
pub(crate) fn implies(facts: &[ConditionExpr], goal: &ConditionExpr) -> bool {
    let known: Vec<&ConditionExpr> = facts.iter().flat_map(conjuncts).collect();
    let present: Vec<Vec<String>> = facts.iter().flat_map(proven_present).collect();
    conjuncts(goal).into_iter().all(|part| {
        known.iter().any(|fact| same(fact, part))
            || matches!(part, ConditionExpr::Compare(_, cmp)
                if cmp.op == Some(ConditionOp::Ne)
                    && cmp.right == Some(ConditionRhs::Value(Value::Null))
                    && present.contains(&cmp.left))
            || absent(part).is_some_and(|path| known.iter().any(|fact| absent(fact) == Some(path)))
    })
}

/// The path a condition proves is missing or null: `${a} == null`, `!(${a} != null)` (the `else` of
/// the branch that has it).
fn absent(expr: &ConditionExpr) -> Option<&Vec<String>> {
    let (cmp, op) = match expr {
        ConditionExpr::Compare(_, cmp) => (cmp, ConditionOp::Eq),
        ConditionExpr::Not(inner) => match inner.as_ref() {
            ConditionExpr::Compare(_, cmp) => (cmp, ConditionOp::Ne),
            _ => return None,
        },
        _ => return None,
    };
    (cmp.op == Some(op) && cmp.right == Some(ConditionRhs::Value(Value::Null))).then_some(&cmp.left)
}

/// Adds `null` to what a schema allows, when its `type` says what it allows.
pub(crate) fn add_null(schema: &mut crate::schema::JsonSchema) {
    use crate::schema::SchemaType;
    match &mut schema.schema_type {
        Some(SchemaType::Single(kind)) if kind != "null" => {
            schema.schema_type = Some(SchemaType::Multiple(vec![kind.clone(), "null".to_owned()]));
        }
        Some(SchemaType::Multiple(kinds)) if !kinds.iter().any(|k| k == "null") => {
            kinds.push("null".to_owned());
        }
        _ => {}
    }
}

/// [`add_null`], also to a schema that does not say what kind it takes.
pub(crate) fn may_be_null(schema: &mut crate::schema::JsonSchema) {
    if schema.schema_type.is_none() {
        let kinds = ["object", "array", "string", "number", "boolean"].map(str::to_owned);
        schema.schema_type = Some(crate::schema::SchemaType::Multiple(kinds.to_vec()));
    }
    add_null(schema);
}

/// Strips `null` from what a schema allows: its `type` list, or a `null` member of its
/// `anyOf`/`oneOf`.
pub(crate) fn strip_null(schema: &mut crate::schema::JsonSchema) {
    use crate::schema::SchemaType;
    if let Some(SchemaType::Multiple(kinds)) = &mut schema.schema_type {
        kinds.retain(|k| k != "null");
        if let [only] = kinds.as_slice() {
            schema.schema_type = Some(SchemaType::Single(only.clone()));
        }
    }
    for members in [&mut schema.any_of, &mut schema.one_of]
        .into_iter()
        .flatten()
    {
        members.retain(|m| m.kinds().is_none_or(|k| k != ["null"]));
    }
}

#[cfg(test)]
mod tests {
    use super::{implies, proven_present};
    use crate::expr::parse_condition;

    fn cond(text: &str) -> crate::expr::ConditionExpr {
        parse_condition(text).unwrap_or(crate::expr::ConditionExpr::All(Vec::new()))
    }

    #[test]
    fn a_condition_proves_what_every_way_it_holds_needs() {
        let paths = |t: &str| proven_present(&cond(t));
        let ab = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(paths("${a.b} != null"), vec![ab.clone()]);
        assert_eq!(paths("${a.b} == null"), Vec::<Vec<String>>::new());
        assert_eq!(paths("${a.b} != 'x'"), Vec::<Vec<String>>::new());
        assert_eq!(paths("(${a.b} > 1 && ${c}) || ${a.b} < 0"), vec![ab]);
        assert!(implies(&[cond("${x}  &&  ${y} == 1")], &cond("${y} == 1")));
        assert!(implies(&[cond("${a.b} == 'x'")], &cond("${a.b} != null")));
        assert!(!implies(&[cond("${x} || ${y}")], &cond("${x}")));
        assert!(!implies(&[], &cond("${x}")));
        let (a, c) = (vec!["a".to_owned()], vec!["c".to_owned()]);
        assert_eq!(paths("!(${a} == null || ${c} == null)"), vec![a.clone(), c]);
        assert_eq!(
            paths("!(${a} == null && ${c} == null)"),
            Vec::<Vec<String>>::new()
        );
        assert_eq!(paths("!(${a} == null && ${a} == null)"), vec![a]);
    }
}
