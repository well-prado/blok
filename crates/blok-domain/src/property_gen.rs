//! Inputs for property checks (ADR 0040): values generated from a contract's `input` schema, and
//! smaller versions of a failing value, so a broken property is reported with the smallest input
//! that still breaks it.
//!
//! Generation is deterministic: a seed and a size give the same value on every machine. Sizes
//! grow from 0, so the first inputs are small, and bounds (`minimum`, `maxLength`, ...) are hit on
//! purpose now and then. A `pattern` is not generated: inputs that miss it are refused by the
//! engine's input check and counted as discarded.

use std::collections::BTreeMap;

use serde_json::{Map, Number, Value};

use crate::schema::JsonSchema;

/// A small deterministic pseudo-random generator (`SplitMix64`), so a run can be repeated from
/// its seed with no dependency.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The seed of a node's run: the run's seed mixed with the node id (FNV-1a), so adding a node
    /// never changes another node's inputs.
    pub fn for_node(seed: u64, node: &str) -> Self {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in node.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        Self(seed ^ hash)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number in `0..n` (0 when `n` is 0).
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next_u64() % n }
    }

    fn index(&mut self, len: usize) -> usize {
        let n = u64::try_from(len).unwrap_or(u64::MAX);
        usize::try_from(self.below(n)).unwrap_or(0)
    }

    fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }

    /// A whole number in `lo..=hi`.
    pub fn between(&mut self, lo: i64, hi: i64) -> i64 {
        if hi <= lo {
            return lo;
        }
        let span = u64::try_from(i128::from(hi) - i128::from(lo) + 1).unwrap_or(u64::MAX);
        let offset = i128::from(self.below(span));
        i64::try_from(i128::from(lo) + offset).unwrap_or(lo)
    }
}

/// A value for `schema`. `size` (0..=100) bounds how big numbers, strings and lists get.
pub fn generate(schema: &JsonSchema, rng: &mut Rng, size: u32) -> Value {
    if let Some(only) = &schema.const_value {
        return only.clone();
    }
    if let Some(values) = schema.enum_values.as_ref().filter(|v| !v.is_empty()) {
        return values[rng.index(values.len())].clone();
    }
    let branches = schema.any_of.as_ref().or(schema.one_of.as_ref());
    if let Some(branches) = branches.filter(|b| !b.is_empty()) {
        return generate(&branches[rng.index(branches.len())], rng, size);
    }
    if let Some(first) = schema.all_of.as_ref().and_then(|all| all.first()) {
        return generate(first, rng, size);
    }
    match pick_kind(schema, rng).as_str() {
        "number" => gen_number(schema, rng, size),
        "string" => Value::String(gen_string(schema, rng, size)),
        "boolean" => Value::Bool(rng.chance(2)),
        "array" => gen_array(schema, rng, size),
        "object" => gen_object(schema, rng, size),
        "null" => Value::Null,
        _ => Value::from(gen_integer(schema, rng, size)), // "integer", and a schema with no type
    }
}

fn pick_kind(schema: &JsonSchema, rng: &mut Rng) -> String {
    match schema.kinds() {
        Some(kinds) if !kinds.is_empty() => {
            let non_null: Vec<&str> = kinds.iter().copied().filter(|k| *k != "null").collect();
            let pool = if non_null.is_empty() || (kinds.len() > non_null.len() && rng.chance(5)) {
                kinds
            } else {
                non_null
            };
            pool[rng.index(pool.len())].to_owned()
        }
        _ if schema.properties.is_some() => "object".to_owned(),
        _ => "integer".to_owned(),
    }
}

/// The whole numbers a schema allows, as `(lo, hi)`.
#[allow(clippy::cast_possible_truncation)]
fn integer_bounds(schema: &JsonSchema) -> (i64, i64) {
    let to_int = |f: f64| f.clamp(-9.0e15, 9.0e15) as i64;
    let lo = schema
        .minimum
        .map(|m| to_int(m.ceil()))
        .into_iter()
        .chain(schema.exclusive_minimum.map(|m| to_int(m.floor()) + 1))
        .max()
        .unwrap_or(i64::MIN / 4);
    let hi = schema
        .maximum
        .map(|m| to_int(m.floor()))
        .into_iter()
        .chain(schema.exclusive_maximum.map(|m| to_int(m.ceil()) - 1))
        .min()
        .unwrap_or(i64::MAX / 4);
    (lo, hi.max(lo))
}

fn gen_integer(schema: &JsonSchema, rng: &mut Rng, size: u32) -> i64 {
    let (lo, hi) = integer_bounds(schema);
    if rng.chance(6) {
        let edges = [lo, hi, 0_i64.clamp(lo, hi), 1_i64.clamp(lo, hi)];
        return edges[rng.index(edges.len())];
    }
    let reach = i64::from(size + 1) * i64::from(size + 1) * 10;
    let center = 0_i64.clamp(lo, hi);
    let from = lo.max(center.saturating_sub(reach));
    let to = hi.min(center.saturating_add(reach));
    rng.between(from, to)
}

#[allow(clippy::cast_precision_loss)]
fn gen_number(schema: &JsonSchema, rng: &mut Rng, size: u32) -> Value {
    let whole = gen_integer(schema, rng, size);
    if rng.chance(2) {
        return Value::from(whole);
    }
    let fraction = rng.between(1, 99) as f64 / 100.0;
    let candidate = whole as f64 + fraction;
    let fits = schema.maximum.is_none_or(|m| candidate <= m)
        && schema.exclusive_maximum.is_none_or(|m| candidate < m);
    Number::from_f64(if fits { candidate } else { whole as f64 })
        .map_or(Value::from(whole), Value::Number)
}

const ALPHABET: &[char] = &[
    'a', 'b', 'c', 'x', 'y', 'z', 'A', 'Z', '0', '1', '9', ' ', '-', '_', '.', 'é', 'ç',
];

fn gen_string(schema: &JsonSchema, rng: &mut Rng, size: u32) -> String {
    if let Some(text) = schema.format.as_deref().and_then(|f| formatted(f, rng)) {
        return text;
    }
    let min = schema.min_length.unwrap_or(0);
    let room = usize::try_from(size / 4 + 4).unwrap_or(8);
    let max = schema
        .max_length
        .unwrap_or(min + room)
        .min(min + room)
        .max(min);
    let len = min + rng.index(max - min + 1);
    (0..len)
        .map(|_| ALPHABET[rng.index(ALPHABET.len())])
        .collect()
}

fn formatted(format: &str, rng: &mut Rng) -> Option<String> {
    let n = rng.below(1000);
    Some(match format {
        "email" => format!("user{n}@example.com"),
        "uuid" => format!("00000000-0000-4000-8000-{n:012}"),
        "date-time" => format!("2026-01-{:02}T10:{:02}:00Z", 1 + n % 28, n % 60),
        "date" => format!("2026-01-{:02}", 1 + n % 28),
        "uri" | "url" => format!("https://example.com/{n}"),
        _ => return None,
    })
}

fn gen_array(schema: &JsonSchema, rng: &mut Rng, size: u32) -> Value {
    let min = schema.min_items.unwrap_or(0);
    let room = usize::try_from(size / 10 + 3).unwrap_or(3);
    let max = schema
        .max_items
        .unwrap_or(min + room)
        .min(min + room)
        .max(min);
    let len = min + rng.index(max - min + 1);
    let any = JsonSchema::any();
    let items = schema.items.as_deref().unwrap_or(&any);
    Value::Array((0..len).map(|_| generate(items, rng, size)).collect())
}

fn gen_object(schema: &JsonSchema, rng: &mut Rng, size: u32) -> Value {
    let empty = BTreeMap::new();
    let properties = schema.properties.as_ref().unwrap_or(&empty);
    let required = schema.required.as_deref().unwrap_or(&[]);
    let mut map = Map::new();
    for (key, property) in properties {
        if required.contains(key) || rng.chance(2) {
            map.insert(key.clone(), generate(property, rng, size));
        }
    }
    Value::Object(map)
}

/// Smaller versions of `value` that still fit `schema`, the boldest first. A shrinker keeps the
/// first one that still breaks the property and asks again, until none does.
pub fn shrink(schema: &JsonSchema, value: &Value) -> Vec<Value> {
    if schema.const_value.is_some() {
        return Vec::new();
    }
    if let Some(values) = schema.enum_values.as_ref() {
        let at = values.iter().position(|v| v == value).unwrap_or(0);
        return values[..at].to_vec();
    }
    let branches = schema.any_of.as_ref().or(schema.one_of.as_ref());
    if let Some(branch) = branches.and_then(|b| b.iter().find(|s| fits_kind(s, value))) {
        return shrink(branch, value);
    }
    match value {
        Value::Bool(true) => vec![Value::Bool(false)],
        Value::Number(n) if n.is_i64() || n.is_u64() => shrink_integer(schema, value),
        Value::Number(n) => n
            .as_f64()
            .map_or_else(Vec::new, |f| shrink_decimal(schema, f)),
        Value::String(text) => shrink_string(schema, text),
        Value::Array(items) => shrink_array(schema, items),
        Value::Object(map) => shrink_object(schema, map),
        _ => Vec::new(),
    }
}

fn fits_kind(schema: &JsonSchema, value: &Value) -> bool {
    schema.kinds().is_none_or(|kinds| {
        kinds
            .iter()
            .any(|k| crate::schema::matches_json_kind(value, k))
    })
}

fn shrink_integer(schema: &JsonSchema, value: &Value) -> Vec<Value> {
    let Some(v) = value.as_i64() else {
        return Vec::new();
    };
    let (lo, hi) = integer_bounds(schema);
    let target = 0_i64.clamp(lo, hi);
    if v == target {
        return Vec::new();
    }
    let mut out = vec![target];
    let mut gap = (i128::from(v) - i128::from(target)) / 2;
    while gap != 0 {
        if let Ok(next) = i64::try_from(i128::from(v) - gap) {
            out.push(next);
        }
        gap /= 2;
    }
    out.dedup();
    out.into_iter().map(Value::from).collect()
}

#[allow(clippy::cast_possible_truncation)]
fn shrink_decimal(schema: &JsonSchema, f: f64) -> Vec<Value> {
    let whole = f.trunc().clamp(-9.0e15, 9.0e15) as i64;
    let mut out = vec![Value::from(whole)];
    out.extend(shrink_integer(schema, &Value::from(whole)));
    out
}

fn shrink_string(schema: &JsonSchema, text: &str) -> Vec<Value> {
    let chars: Vec<char> = text.chars().collect();
    let min = schema.min_length.unwrap_or(0);
    let mut out: Vec<String> = Vec::new();
    if schema.format.is_some() {
        return Vec::new();
    }
    if chars.len() > min {
        out.push(chars[..min].iter().collect());
        out.push(chars[..min.max(chars.len() / 2)].iter().collect());
        out.push(chars[..chars.len() - 1].iter().collect());
    }
    if chars.iter().any(|c| *c != 'a') {
        out.push("a".repeat(chars.len()));
    }
    out.dedup();
    out.retain(|candidate: &String| candidate != text);
    out.into_iter().map(Value::String).collect()
}

fn shrink_array(schema: &JsonSchema, items: &[Value]) -> Vec<Value> {
    let min = schema.min_items.unwrap_or(0);
    let mut out = Vec::new();
    if items.len() > min {
        out.push(Value::Array(items[..min].to_vec()));
        out.push(Value::Array(items[..min.max(items.len() / 2)].to_vec()));
        for skip in 0..items.len().min(8) {
            let rest = items.iter().enumerate().filter(|(i, _)| *i != skip);
            out.push(Value::Array(rest.map(|(_, v)| v.clone()).collect()));
        }
    }
    let any = JsonSchema::any();
    let item_schema = schema.items.as_deref().unwrap_or(&any);
    for (at, item) in items.iter().enumerate().take(8) {
        for smaller in shrink(item_schema, item).into_iter().take(4) {
            let mut copy = items.to_vec();
            copy[at] = smaller;
            out.push(Value::Array(copy));
        }
    }
    out.dedup();
    out
}

fn shrink_object(schema: &JsonSchema, map: &Map<String, Value>) -> Vec<Value> {
    let required = schema.required.as_deref().unwrap_or(&[]);
    let mut out = Vec::new();
    for key in map.keys().filter(|k| !required.contains(k)) {
        let mut copy = map.clone();
        copy.remove(key);
        out.push(Value::Object(copy));
    }
    let any = JsonSchema::any();
    for (key, value) in map {
        let field = schema
            .properties
            .as_ref()
            .and_then(|p| p.get(key))
            .unwrap_or(&any);
        for smaller in shrink(field, value).into_iter().take(6) {
            let mut copy = map.clone();
            copy.insert(key.clone(), smaller);
            out.push(Value::Object(copy));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::schema::validate_and_apply_defaults;

    fn schema(raw: Value) -> JsonSchema {
        serde_json::from_value(raw).unwrap_or_default()
    }

    #[test]
    fn generated_values_fit_their_schema_and_repeat_from_the_seed() {
        let s = schema(json!({
            "type": "object",
            "required": ["gross", "parts", "kind"],
            "properties": {
                "gross": { "type": "integer", "minimum": 1, "maximum": 1_000_000 },
                "rate": { "type": "number", "minimum": 0, "maximum": 1 },
                "kind": { "enum": ["pix", "card"] },
                "note": { "type": "string", "maxLength": 5 },
                "email": { "type": "string", "format": "email" },
                "parts": { "type": "array", "minItems": 1, "maxItems": 4,
                           "items": { "type": "integer", "minimum": 0 } }
            }
        }));
        let mut a = Rng::new(7);
        let mut b = Rng::new(7);
        for size in 0..100 {
            let value = generate(&s, &mut a, size);
            assert_eq!(value, generate(&s, &mut b, size));
            assert!(
                validate_and_apply_defaults(&s, value.clone()).is_ok(),
                "{value}"
            );
        }
    }

    #[test]
    fn shrinking_walks_down_to_the_bounds() {
        let s = schema(json!({ "type": "integer", "minimum": 3 }));
        let candidates = shrink(&s, &json!(1000));
        assert_eq!(candidates.first(), Some(&json!(3)));
        assert_eq!(shrink(&s, &json!(3)), Vec::<Value>::new());
        let list =
            schema(json!({ "type": "array", "minItems": 1, "items": { "type": "integer" } }));
        assert_eq!(shrink(&list, &json!([5, 6, 7])).first(), Some(&json!([5])));
        let obj = schema(json!({ "type": "object", "required": ["a"],
            "properties": { "a": { "type": "string" }, "b": { "type": "integer" } } }));
        let shrunk = shrink(&obj, &json!({ "a": "xyz", "b": 4 }));
        assert_eq!(shrunk.first(), Some(&json!({ "a": "xyz" })));
        assert!(shrunk.contains(&json!({ "a": "", "b": 4 })));
    }

    #[test]
    fn node_seeds_differ_but_repeat() {
        assert_eq!(
            Rng::for_node(1, "a@1").next_u64(),
            Rng::for_node(1, "a@1").next_u64()
        );
        assert_ne!(
            Rng::for_node(1, "a@1").next_u64(),
            Rng::for_node(1, "b@1").next_u64()
        );
    }
}
