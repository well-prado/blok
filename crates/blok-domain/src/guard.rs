//! What a workflow condition proves when it holds, or when it does not (an `else` branch), for
//! the static checker: which paths it shows are there (not null) or null, and whether one
//! condition implies another (BLOK-141, 145, 151, 180).

use serde_json::Value;

use crate::expr::{Condition, ConditionExpr, ConditionOp, ConditionRhs};

/// The `&&`-joined parts of a condition (the condition itself when it is not a conjunction).
fn conjuncts(expr: &ConditionExpr) -> Vec<&ConditionExpr> {
    match expr {
        ConditionExpr::All(items) => items.iter().flat_map(conjuncts).collect(),
        other => vec![other],
    }
}

/// The paths a condition shows are there (neither missing nor null) and those it shows read
/// nothing (missing or null), when it comes out `holds`.
#[derive(Debug, Default, PartialEq)]
struct Proof {
    present: Vec<Vec<String>>,
    null: Vec<Vec<String>>,
}

impl Proof {
    fn union(sides: impl Iterator<Item = Self>) -> Self {
        sides.fold(Self::default(), |mut all, side| {
            all.present.extend(side.present);
            all.null.extend(side.null);
            all
        })
    }

    /// What every side proves: all a condition that holds one way or another can rely on.
    fn common(mut sides: impl Iterator<Item = Self>) -> Self {
        let first = sides.next().unwrap_or_default();
        sides.fold(first, |kept, side| Self {
            present: kept
                .present
                .into_iter()
                .filter(|p| side.present.contains(p))
                .collect(),
            null: kept
                .null
                .into_iter()
                .filter(|p| side.null.contains(p))
                .collect(),
        })
    }
}

/// `!` flips what is known; `&&` that holds and `||` that fails prove what each part proves, and
/// `||` that holds and `&&` that fails only what every part proves.
fn proof(expr: &ConditionExpr, holds: bool) -> Proof {
    match expr {
        ConditionExpr::Compare(_, cmp) => compare_proof(cmp, holds),
        ConditionExpr::Not(inner) => proof(inner, !holds),
        ConditionExpr::All(items) if holds => Proof::union(items.iter().map(|i| proof(i, true))),
        ConditionExpr::All(items) => Proof::common(items.iter().map(|i| proof(i, false))),
        ConditionExpr::Any(items) if holds => Proof::common(items.iter().map(|i| proof(i, true))),
        ConditionExpr::Any(items) => Proof::union(items.iter().map(|i| proof(i, false))),
    }
}

fn compare_proof(cmp: &Condition, holds: bool) -> Proof {
    let mut out = Proof::default();
    let Some(op) = cmp.op else {
        if holds {
            out.present.push(cmp.left.clone());
        }
        return out;
    };
    let left = cmp.left.clone();
    match (op, cmp.right.as_ref(), holds) {
        (ConditionOp::Ne, Some(ConditionRhs::Value(Value::Null)), true)
        | (ConditionOp::Eq, Some(ConditionRhs::Value(Value::Null)), false) => {
            out.present.push(left);
        }
        (ConditionOp::Eq, Some(ConditionRhs::Value(Value::Null)), true)
        | (ConditionOp::Ne, Some(ConditionRhs::Value(Value::Null)), false) => out.null.push(left),
        (ConditionOp::Eq, Some(ConditionRhs::Value(_)), true) => out.present.push(left),
        (op, right, true) if op.is_ordered() => {
            out.present.push(left);
            if let Some(ConditionRhs::Path(path)) = right {
                out.present.push(path.clone());
            }
        }
        _ => {}
    }
    out
}

/// The paths a condition proves are there (neither missing nor null) when it holds:
/// `${a.b} != null`, `${a.b} == 'x'`, `${a.b}` (true), `${a.b} > 1`, `!(${a.b} == null)`, each part
/// of an `&&`, what every side of an `||` proves, and what each part of a negated `||` proves.
pub(crate) fn proven_present(expr: &ConditionExpr) -> Vec<Vec<String>> {
    proof(expr, true).present
}

/// The paths a condition proves read nothing (missing or null) when it holds: `${a.b} == null`,
/// `!(${a.b} != null)`, and the same through `&&`, `||` and `!` as [`proven_present`].
pub(crate) fn proven_null(expr: &ConditionExpr) -> Vec<Vec<String>> {
    proof(expr, true).null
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
    })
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

/// Lets a schema be null too: what a field reads through a value that may be null.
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

/// Narrows a schema that allows `null` to `null` alone: a value a condition proves is null.
pub(crate) fn only_null(schema: &mut crate::schema::JsonSchema) {
    if schema.kinds().is_some_and(|kinds| kinds.contains(&"null")) {
        *schema = crate::schema::JsonSchema::kind("null");
    }
}

#[cfg(test)]
mod tests {
    use super::{implies, proven_null, proven_present};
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
    }

    #[test]
    fn a_failed_condition_proves_what_every_way_it_fails_needs() {
        let ab = vec!["a".to_owned(), "b".to_owned()];
        let failed = |t: &str| cond(&format!("!({t})"));
        assert_eq!(proven_present(&failed("${a.b} == null")), vec![ab.clone()]);
        assert_eq!(proven_null(&failed("${a.b} != null")), vec![ab.clone()]);
        assert_eq!(proven_null(&cond("${a.b} == null")), vec![ab.clone()]);
        assert_eq!(
            proven_present(&failed("${a.b} == null || ${c} == 1")),
            vec![ab.clone()]
        );
        assert_eq!(
            proven_null(&failed("${a.b} != null && ${c} != null")),
            Vec::<Vec<String>>::new()
        );
        assert_eq!(
            proven_null(&failed("(${a.b} != null && ${c}) || ${a.b} != null")),
            vec![ab]
        );
        assert_eq!(
            proven_present(&failed("${a.b} == 'x'")),
            Vec::<Vec<String>>::new()
        );
        assert_eq!(proven_present(&failed("${a.b}")), Vec::<Vec<String>>::new());
        assert_eq!(
            proven_present(&failed("${a.b} > 1")),
            Vec::<Vec<String>>::new()
        );
    }
}
