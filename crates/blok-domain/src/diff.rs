//! What changed between two versions of a workflow, said by block and field (BLOK-449): a text
//! diff of its JSON says a moved step was deleted and written again.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::{Map, Value};

/// The lists of entries inside an entry, apart from the branches of `conditions`.
const INSIDE: [&str; 4] = ["steps", "parallel", "undo", "onError"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Added,
    Removed,
    Changed,
    /// It is the same, somewhere else.
    Moved,
}

/// One block of a workflow, or the workflow itself, that is not as it was.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BlockChange {
    pub change: Kind,
    /// The name of its step or wait; a block with none says its kind, and the workflow's own
    /// fields have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    /// Its JSON pointer in the newer version, or in the older one when it was removed.
    pub at: String,
    /// It changed and moved too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub moved: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldChange>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldChange {
    /// `inputs.params.id`.
    pub field: String,
    /// Absent when the field is new.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    /// Absent when the field was taken out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
}

/// Where a block is.
#[derive(Clone, Default)]
struct Place {
    /// The block that holds it, by its position among the blocks; none at the top.
    holder: Option<usize>,
    /// In which of its lists: `undo`, or what the branch asks.
    list: String,
    /// The branch's position.
    branch: Option<usize>,
}

/// An entry without the entries inside it.
struct Block {
    name: Option<String>,
    kind: &'static str,
    at: String,
    place: Place,
    fields: Map<String, Value>,
}

impl Block {
    fn label(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.kind.to_owned())
    }

    fn change(&self, change: Kind) -> BlockChange {
        BlockChange {
            change,
            block: Some(self.label()),
            at: self.at.clone(),
            moved: false,
            fields: Vec::new(),
        }
    }
}

/// What takes the workflow `before` to `after`, both as in their files or both as they were
/// loaded: the workflow's own fields first, then its blocks as `after` has them, then the removed.
pub fn workflow_changes(before: &Value, after: &Value) -> Vec<BlockChange> {
    let mut changes = Vec::new();
    let fields = own_fields(before, after);
    if !fields.is_empty() {
        changes.push(BlockChange {
            change: Kind::Changed,
            block: None,
            at: String::new(),
            moved: false,
            fields,
        });
    }
    let (old, new) = (blocks(before), blocks(after));
    let pairs = pair(&old, &new);
    let moved = moved(&old, &new, &pairs);
    for (index, block) in new.iter().enumerate() {
        let Some(&was) = pairs.get(&index) else {
            changes.push(block.change(Kind::Added));
            continue;
        };
        let mut fields = Vec::new();
        compare_maps(&old[was].fields, &block.fields, "", &mut fields);
        let moved = moved.contains(&index);
        if !fields.is_empty() || moved {
            let kind = if fields.is_empty() {
                Kind::Moved
            } else {
                Kind::Changed
            };
            let mut change = block.change(kind);
            change.moved = moved && kind == Kind::Changed;
            change.fields = fields;
            changes.push(change);
        }
    }
    let gone = |index: &usize| !pairs.values().any(|was| was == index);
    let gone = (0..old.len()).filter(gone);
    changes.extend(gone.map(|index| old[index].change(Kind::Removed)));
    changes
}

/// The fields of two JSON objects that differ, as `before` and `after`.
pub fn field_changes(before: &Value, after: &Value) -> Vec<FieldChange> {
    let mut fields = Vec::new();
    compare(Some(before), Some(after), "", &mut fields);
    fields
}

fn own_fields(before: &Value, after: &Value) -> Vec<FieldChange> {
    let own = |workflow: &Value| {
        let mut own = workflow.as_object().cloned().unwrap_or_default();
        own.remove("steps");
        // Says which file describes the format, not what the workflow does.
        own.remove("$schema");
        own
    };
    let mut fields = Vec::new();
    compare_maps(&own(before), &own(after), "", &mut fields);
    fields
}

fn compare_maps(
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    at: &str,
    out: &mut Vec<FieldChange>,
) {
    let new = after.keys().filter(|key| !before.contains_key(*key));
    for key in before.keys().chain(new) {
        let at = if at.is_empty() {
            key.clone()
        } else {
            format!("{at}.{key}")
        };
        compare(before.get(key), after.get(key), &at, out);
    }
}

/// Objects field by field; anything else whole.
fn compare(before: Option<&Value>, after: Option<&Value>, at: &str, out: &mut Vec<FieldChange>) {
    match (before, after) {
        (Some(Value::Object(old)), Some(Value::Object(new))) => compare_maps(old, new, at, out),
        _ if nothing(before) && nothing(after) => {}
        _ if before == after => {}
        _ => out.push(FieldChange {
            field: at.to_owned(),
            before: before.cloned(),
            after: after.cloned(),
        }),
    }
}

/// A field left out and a null one say the same.
fn nothing(value: Option<&Value>) -> bool {
    value.is_none_or(Value::is_null)
}

fn blocks(workflow: &Value) -> Vec<Block> {
    let mut out = Vec::new();
    if let Some(steps) = workflow.get("steps") {
        list(steps, "/steps", &Place::default(), &mut out);
    }
    out
}

fn list(entries: &Value, at: &str, place: &Place, out: &mut Vec<Block>) {
    let entries = entries.as_array().into_iter().flatten().enumerate();
    for (index, entry) in entries {
        if let Some(entry) = entry.as_object() {
            block(entry, &format!("{at}/{index}"), place, out);
        }
    }
}

fn block(entry: &Map<String, Value>, at: &str, place: &Place, out: &mut Vec<Block>) {
    let me = Some(out.len());
    let mut fields = entry.clone();
    let inside: Vec<_> = INSIDE
        .into_iter()
        .filter_map(|key| Some((key, fields.remove(key)?)))
        .collect();
    let branches = fields.remove("conditions");
    let branches = branches.as_ref().and_then(Value::as_array);
    if let Some(branches) = branches {
        let asked = |branch: &Value| branch.get("if").cloned().unwrap_or(Value::Null);
        fields.insert("if".to_owned(), branches.iter().map(asked).collect());
    }
    let name = ["name", "transaction"]
        .iter()
        .find_map(|key| entry.get(*key));
    out.push(Block {
        name: name.and_then(Value::as_str).map(str::to_owned),
        kind: kind(entry),
        at: at.to_owned(),
        place: place.clone(),
        fields,
    });
    for (key, entries) in inside {
        let place = Place {
            holder: me,
            list: key.to_owned(),
            branch: None,
        };
        list(&entries, &format!("{at}/{key}"), &place, out);
    }
    for (index, branch) in branches.into_iter().flatten().enumerate() {
        let (key, asked) = match branch.get("if").and_then(Value::as_str) {
            Some(asked) => ("steps", asked),
            None => ("else", "else"),
        };
        let place = Place {
            holder: me,
            list: asked.to_owned(),
            branch: Some(index),
        };
        let at = format!("{at}/conditions/{index}/{key}");
        list(branch.get(key).unwrap_or(&Value::Null), &at, &place, out);
    }
}

fn kind(entry: &Map<String, Value>) -> &'static str {
    let kinds = ["conditions", "parallel", "transaction", "wait", "fail"];
    let found = kinds.into_iter().find(|kind| entry.contains_key(*kind));
    found.unwrap_or("step")
}

/// The old block of each new one, by position: the block of its name (of its kind, for one with no
/// name), the one that says the same first.
fn pair(old: &[Block], new: &[Block]) -> BTreeMap<usize, usize> {
    let mut left: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
    for (index, block) in old.iter().enumerate() {
        left.entry(known_as(block)).or_default().push(index);
    }
    let mut pairs = BTreeMap::new();
    for same in [true, false] {
        for (index, block) in new.iter().enumerate() {
            let left = left.entry(known_as(block)).or_default();
            let fits = |was: &usize| !same || old[*was].fields == block.fields;
            if !pairs.contains_key(&index)
                && let Some(at) = left.iter().position(fits)
            {
                pairs.insert(index, left.remove(at));
            }
        }
    }
    pairs
}

fn known_as(block: &Block) -> (&str, &str) {
    let named = block.name.as_deref().map(|name| ("", name));
    named.unwrap_or((block.kind, ""))
}

/// The new blocks in another list than before, or in another order in it: the fewest that say the
/// new order.
fn moved(old: &[Block], new: &[Block], pairs: &BTreeMap<usize, usize>) -> BTreeSet<usize> {
    let mut moved = BTreeSet::new();
    let mut lists: BTreeMap<_, Vec<(usize, usize)>> = BTreeMap::new();
    for (&index, &was) in pairs {
        let (from, to) = (&old[was].place, &new[index].place);
        let holder = to.holder.and_then(|holder| pairs.get(&holder).copied());
        let same_list = from.list == to.list || (from.branch.is_some() && from.branch == to.branch);
        if holder == from.holder && to.holder.is_some() == from.holder.is_some() && same_list {
            let list = (to.holder, to.list.as_str(), to.branch);
            lists.entry(list).or_default().push((index, was));
        } else {
            moved.insert(index);
        }
    }
    for list in lists.values() {
        let kept = longest_rising(list);
        moved.extend(
            list.iter()
                .map(|(index, _)| *index)
                .filter(|i| !kept.contains(i)),
        );
    }
    moved
}

/// The most blocks of `list` (new and old position, in the new order) whose old order holds.
fn longest_rising(list: &[(usize, usize)]) -> BTreeSet<usize> {
    // The longest chain that ends at each block, and the block before it.
    let mut chains: Vec<(usize, Option<usize>)> = Vec::new();
    for (at, (_, was)) in list.iter().enumerate() {
        let before = (0..at).filter(|&i| list[i].1 < *was);
        let best = before.max_by_key(|&i| (chains[i].0, std::cmp::Reverse(i)));
        chains.push((best.map_or(1, |i| chains[i].0 + 1), best));
    }
    let mut at = (0..chains.len()).max_by_key(|&i| (chains[i].0, std::cmp::Reverse(i)));
    let mut kept = BTreeSet::new();
    while let Some(i) = at {
        kept.insert(list[i].0);
        at = chains[i].1;
    }
    kept
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    /// `+ receipt`, `~ paid timeout`, `- coupon`, `> notify`: as a person reads it.
    fn said(before: &Value, after: &Value) -> Vec<String> {
        let sign = |change: &BlockChange| match change.change {
            Kind::Added => "+",
            Kind::Removed => "-",
            Kind::Moved => ">",
            Kind::Changed if change.moved => "~>",
            Kind::Changed => "~",
        };
        let fields = |change: &BlockChange| {
            let names = change.fields.iter().map(|field| field.field.as_str());
            names.collect::<Vec<_>>().join(",")
        };
        workflow_changes(before, after)
            .iter()
            .map(|change| {
                let block = change.block.as_deref().unwrap_or("(workflow)");
                format!("{} {block} {}", sign(change), fields(change))
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn step(name: &str) -> Value {
        json!({ "name": name, "node": "a/b@1", "inputs": { "x": 1 } })
    }

    fn flow(steps: &Value) -> Value {
        json!({ "name": "orders/create", "steps": steps })
    }

    #[test]
    fn it_says_blocks_and_fields_as_a_person_would() {
        let paid = |timeout: &str| json!({ "name": "paid", "wait": { "event": "paid", "timeout": timeout } });
        let before = flow(&json!([step("order"), step("coupon"), paid("15m")]));
        let mut after = flow(&json!([step("order"), paid("30m"), step("receipt")]));
        after["description"] = json!("Takes an order.");
        let changes = workflow_changes(&before, &after);
        assert_eq!(
            said(&before, &after),
            [
                "~ (workflow) description",
                "~ paid wait.timeout",
                "+ receipt",
                "- coupon"
            ]
        );
        let field = &changes[1].fields[0];
        assert_eq!(
            (&field.before, &field.after),
            (&Some(json!("15m")), &Some(json!("30m")))
        );
        assert_eq!(changes[3].at, "/steps/1");
        assert_eq!(said(&after, &after), Vec::<String>::new());
    }

    #[test]
    fn a_step_put_first_does_not_move_the_others() {
        let before = flow(&json!([step("a"), step("b"), step("c")]));
        assert_eq!(
            said(
                &before,
                &flow(&json!([step("new"), step("a"), step("b"), step("c")]))
            ),
            ["+ new"]
        );
        assert_eq!(
            said(&before, &flow(&json!([step("c"), step("a"), step("b")]))),
            ["> c"]
        );
    }

    #[test]
    fn a_step_that_goes_into_a_branch_moved_and_what_is_beside_it_did_not() {
        let when = |cond: &str, steps: Value| json!({ "conditions": [{ "if": cond, "steps": steps }, { "else": [step("no")] }] });
        let before = flow(&json!([step("a"), when("${a.x} == 1", json!([step("b")]))]));
        let after = flow(&json!([when("${a.x} == 1", json!([step("b"), step("a")]))]));
        assert_eq!(said(&before, &after), ["> a"]);
        // Another question of the same branch leaves its steps where they are.
        let after = flow(&json!([step("a"), when("${a.x} == 2", json!([step("b")]))]));
        assert_eq!(said(&before, &after), ["~ conditions if"]);
    }

    #[test]
    fn what_is_inside_a_step_is_said_of_what_is_inside() {
        let undo = |x: u32| {
            let mut order = step("order");
            order["undo"] = json!([{ "name": "back", "node": "a/c@1", "inputs": { "x": x } }]);
            flow(&json!([order, { "transaction": "tx", "steps": [step("t")] }]))
        };
        assert_eq!(said(&undo(1), &undo(2)), ["~ back inputs.x"]);
        assert_eq!(
            workflow_changes(&undo(1), &undo(2))[0].at,
            "/steps/0/undo/0"
        );
    }

    #[test]
    fn two_blocks_with_no_name_are_told_apart_by_what_they_say() {
        let fail = |code: &str| json!({ "fail": code, "if": "${a.x} == 1" });
        let before = flow(&json!([step("a"), fail("sold_out")]));
        let after = flow(&json!([step("a"), fail("closed"), fail("sold_out")]));
        assert_eq!(said(&before, &after), ["+ fail"]);
    }
}
