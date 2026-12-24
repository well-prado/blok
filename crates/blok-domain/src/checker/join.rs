//! What a step made in every branch of a `conditions` block with an `else` reads as after the
//! block (BLOK-313): the type that holds whichever branch ran.

use std::collections::BTreeMap;

use super::Visible;
use crate::guard::add_null;
use crate::ir::{Branch, Entry};
use crate::schema::{AdditionalProperties, JsonSchema, SchemaType};

/// The steps that exist whichever branch ran, with their joined types, and the ones whose types
/// have nothing in common (a list in one branch, an object in another).
#[derive(Default)]
pub(super) struct Joined {
    pub(super) steps: Visible,
    pub(super) mixed: Vec<String>,
}

/// Joins what is readable at the end of each branch that goes on; `known` is what was readable
/// before the block, and `skippable` says a step has an `if` of its own.
pub(super) fn join_ends(
    ends: &[Visible],
    known: &Visible,
    skippable: impl Fn(&str) -> bool,
) -> Joined {
    let mut joined = Joined::default();
    let Some((first, others)) = ends.split_first() else {
        return joined;
    };
    for (name, shape) in first {
        let everywhere = others.iter().all(|end| end.contains_key(name));
        if name == "prev" || known.contains_key(name) || !everywhere || skippable(name) {
            continue;
        }
        let mut shapes = others.iter().map(|end| end[name].as_ref());
        match shapes.try_fold(shape.clone(), |so_far, next| {
            both_outputs(so_far.as_ref(), next)
        }) {
            Ok(shape) => {
                joined.steps.insert(name.clone(), shape);
            }
            Err(Mixed) => joined.mixed.push(name.clone()),
        }
    }
    joined
}

/// Whether the run may go on after `branch`: one that ends in a `fail` with no `if` stops it.
pub(super) fn goes_on(branch: &Branch) -> bool {
    let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
    !steps
        .iter()
        .any(|entry| matches!(entry, Entry::Fail(fail) if fail.condition.is_none()))
}

/// Two outputs nothing reads both of: one is a list, the other an object.
struct Mixed;

/// The type of an output that is `a` or `b` (`None`: not known).
fn both_outputs(
    a: Option<&JsonSchema>,
    b: Option<&JsonSchema>,
) -> Result<Option<JsonSchema>, Mixed> {
    let (Some(a), Some(b)) = (a, b) else {
        return Ok(None);
    };
    match (a.single_type(), b.single_type()) {
        (Some(x), Some(y)) if x != y => Err(Mixed),
        _ => Ok(Some(either(a, b))),
    }
}

/// The type of a value that fits `a` or `b`.
fn either(a: &JsonSchema, b: &JsonSchema) -> JsonSchema {
    if a == b {
        return a.clone();
    }
    let (Some(of_a), Some(of_b)) = (a.kinds(), b.kinds()) else {
        return JsonSchema::any();
    };
    let nullable = of_a.contains(&"null") || of_b.contains(&"null");
    let mut kinds: Vec<&str> = Vec::new();
    for kind in of_a.iter().chain(&of_b).copied() {
        if kind != "null" && !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    if kinds.contains(&"number") {
        kinds.retain(|kind| *kind != "integer");
    }
    let mut out = match kinds.as_slice() {
        ["object"] => part(a, "object", &of_a, b, &of_b, either_object),
        ["array"] => part(a, "array", &of_a, b, &of_b, either_list),
        _ => plain(&kinds),
    };
    if nullable {
        add_null(&mut out);
    }
    out
}

/// Joins the two with `join`, or takes the only one that is not just null.
fn part(
    a: &JsonSchema,
    kind: &str,
    of_a: &[&str],
    b: &JsonSchema,
    of_b: &[&str],
    join: fn(&JsonSchema, &JsonSchema) -> JsonSchema,
) -> JsonSchema {
    let unread = |s: &JsonSchema| s.any_of.is_some() || s.one_of.is_some() || s.all_of.is_some();
    match (of_a.contains(&kind), of_b.contains(&kind)) {
        (true, false) if !unread(a) => a.clone(),
        (false, true) if !unread(b) => b.clone(),
        // Its fields are in its members, which are not looked into.
        _ if unread(a) || unread(b) => plain(&[kind]),
        _ => join(a, b),
    }
}

fn plain(kinds: &[&str]) -> JsonSchema {
    let schema_type = match kinds {
        [] => None,
        [only] => Some(SchemaType::Single((*only).to_owned())),
        many => Some(SchemaType::Multiple(
            many.iter().map(|kind| (*kind).to_owned()).collect(),
        )),
    };
    JsonSchema {
        schema_type,
        ..JsonSchema::default()
    }
}

fn either_list(a: &JsonSchema, b: &JsonSchema) -> JsonSchema {
    match (&a.items, &b.items) {
        (Some(x), Some(y)) => JsonSchema::array(either(x, y)),
        _ => plain(&["array"]),
    }
}

/// A field only one of the two has reads as null when the other ran.
fn either_object(a: &JsonSchema, b: &JsonSchema) -> JsonSchema {
    let (Some(of_a), Some(of_b)) = (&a.properties, &b.properties) else {
        return plain(&["object"]);
    };
    let mut properties = BTreeMap::new();
    for name in of_a.keys().chain(of_b.keys()) {
        let field = match (of_a.get(name), of_b.get(name)) {
            (Some(x), Some(y)) => either(x, y),
            (Some(x), None) => only_in_one(x, b),
            (None, Some(y)) => only_in_one(y, a),
            (None, None) => continue,
        };
        properties.insert(name.clone(), field);
    }
    let always = |s: &JsonSchema, name: &String| s.required.iter().flatten().any(|r| r == name);
    let required = properties
        .keys()
        .filter(|name| always(a, name) && always(b, name))
        .cloned()
        .collect();
    let out = JsonSchema::object(properties, required);
    if a.is_closed() && b.is_closed() {
        return out.closed();
    }
    out
}

fn only_in_one(field: &JsonSchema, other: &JsonSchema) -> JsonSchema {
    match &other.additional_properties {
        Some(AdditionalProperties::Bool(false)) => {
            let mut field = field.clone();
            add_null(&mut field);
            field
        }
        _ => JsonSchema::any(),
    }
}
