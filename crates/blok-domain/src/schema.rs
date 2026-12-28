//! Strict JSON Schema model, validation, default application, coercion, and canonical formatting.

use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

/// JSON Schema `type` keyword (either a single type name or a union like `["string", "null"]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SchemaType {
    Single(String),
    Multiple(Vec<String>),
}

impl SchemaType {
    pub fn as_single(&self) -> Option<&str> {
        match self {
            Self::Single(kind) => Some(kind.as_str()),
            Self::Multiple(_) => None,
        }
    }

    pub fn kinds(&self) -> Vec<&str> {
        match self {
            Self::Single(kind) => vec![kind.as_str()],
            Self::Multiple(kinds) => kinds.iter().map(String::as_str).collect(),
        }
    }
}

/// JSON Schema `additionalProperties` keyword.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AdditionalProperties {
    Bool(bool),
    Schema(Box<JsonSchema>),
}

/// Language-neutral JSON Schema (Draft 2020-12 subset used across Blok contracts).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JsonSchema {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub schema_type: Option<SchemaType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<BTreeMap<String, JsonSchema>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Box<JsonSchema>>,
    #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<Value>>,
    /// `const`: the one value allowed; `Some(Value::Null)` when it is `null`.
    #[serde(
        rename = "const",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub const_value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_properties: Option<AdditionalProperties>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub any_of: Option<Vec<JsonSchema>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub one_of: Option<Vec<JsonSchema>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_of: Option<Vec<JsonSchema>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `Some(Value::Null)` for `"default": null`, `None` when there is no default.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub default: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclusive_minimum: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclusive_maximum: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_items: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unique_items: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_properties: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_properties: Option<usize>,
}

/// A keyword that is written is present, `null` included (`"default": null`, `"const": null`):
/// serde reads a plain `Option<Value>` null as absent.
fn present<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(de).map(Some)
}

/// The keywords `validate_and_apply_defaults` checks, and annotations it may ignore.
const KNOWN_KEYWORDS: &[&str] = &[
    "type",
    "properties",
    "required",
    "items",
    "enum",
    "const",
    "additionalProperties",
    "anyOf",
    "oneOf",
    "allOf",
    "description",
    "default",
    "format",
    "pattern",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minProperties",
    "maxProperties",
    "title",
    "$schema",
    "$id",
    "$comment",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
];

/// The keywords of a raw schema (and of the schemas inside it) that the validator does not
/// check, each as `<path>: "<keyword>"` (`properties.kind: "not"`), sorted. An `x-` extension
/// is an annotation. A schema that is not an object (`true`) has none.
pub fn unchecked_keywords(raw: &Value) -> Vec<String> {
    let mut out = Vec::new();
    each_schema(raw, "", &mut |map, at| {
        for key in map.keys() {
            if !KNOWN_KEYWORDS.contains(&key.as_str()) && !key.starts_with("x-") {
                out.push(named(at, &format!("\"{key}\"")));
            }
        }
    });
    out.sort();
    out
}

/// Each `pattern` of a raw schema (and of the schemas inside it) that does not compile, which the
/// validator skips: `(<path>: "pattern" "<pattern>", why)`, sorted. A look-ahead (`(?!..)`), a
/// look-behind and a backreference are valid in JavaScript and not here.
pub fn bad_patterns(raw: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    each_schema(raw, "", &mut |map, at| {
        if let Some(pattern) = map.get("pattern").and_then(Value::as_str)
            && let Err(err) = Regex::new(pattern)
        {
            let text = err.to_string();
            let why = text.lines().last().unwrap_or_default();
            let why = why.trim_start_matches("error: ").to_owned();
            out.push((named(at, &format!("\"pattern\" \"{pattern}\"")), why));
        }
    });
    out.sort();
    out
}

fn named(at: &str, what: &str) -> String {
    if at.is_empty() {
        what.to_owned()
    } else {
        format!("{at}: {what}")
    }
}

/// Calls `see` with a raw schema and each one inside it, and its path.
fn each_schema(raw: &Value, at: &str, see: &mut dyn FnMut(&Map<String, Value>, &str)) {
    let Some(map) = raw.as_object() else {
        return;
    };
    see(map, at);
    if let Some(props) = map.get("properties").and_then(Value::as_object) {
        for (name, inner) in props {
            each_schema(inner, &join_path(&join_path(at, "properties"), name), see);
        }
    }
    for key in ["items", "additionalProperties"] {
        if let Some(inner) = map.get(key) {
            each_schema(inner, &join_path(at, key), see);
        }
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        let members = map.get(key).and_then(Value::as_array);
        for (i, inner) in members.into_iter().flatten().enumerate() {
            each_schema(inner, &format!("{}[{i}]", join_path(at, key)), see);
        }
    }
}

impl JsonSchema {
    pub fn any() -> Self {
        Self::default()
    }

    pub fn kind(name: &str) -> Self {
        Self {
            schema_type: Some(SchemaType::Single(name.to_owned())),
            ..Self::default()
        }
    }

    pub fn object(properties: BTreeMap<String, Self>, required: Vec<String>) -> Self {
        Self {
            schema_type: Some(SchemaType::Single("object".to_owned())),
            properties: Some(properties),
            required: if required.is_empty() {
                None
            } else {
                Some(required)
            },
            ..Self::default()
        }
    }

    pub fn array(items: Self) -> Self {
        Self {
            schema_type: Some(SchemaType::Single("array".to_owned())),
            items: Some(Box::new(items)),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_description(mut self, text: &str) -> Self {
        self.description = Some(text.to_owned());
        self
    }

    pub fn with_default(mut self, default: Value) -> Self {
        self.default = Some(default);
        self
    }

    pub fn closed(mut self) -> Self {
        self.additional_properties = Some(AdditionalProperties::Bool(false));
        self
    }

    /// Whether an object of this type may hold no other field than its `properties`.
    pub const fn is_closed(&self) -> bool {
        matches!(
            self.additional_properties,
            Some(AdditionalProperties::Bool(false))
        )
    }

    pub fn single_type(&self) -> Option<&str> {
        self.schema_type.as_ref().and_then(SchemaType::as_single)
    }

    pub fn kinds(&self) -> Option<Vec<&str>> {
        if let Some(st) = &self.schema_type {
            return Some(st.kinds());
        }
        if let Some(only) = &self.const_value {
            return Some(vec![json_kind_name(only)]);
        }
        if let Some(members) = self.any_of.as_ref().or(self.one_of.as_ref()) {
            let mut out = Vec::new();
            for member in members {
                let inner = member.kinds()?;
                for kind in inner {
                    if !out.contains(&kind) {
                        out.push(kind);
                    }
                }
            }
            return Some(out);
        }
        None
    }

    pub fn as_kind(&self, kind: &str) -> Option<&Self> {
        if self.schema_type.is_some() {
            return Some(self);
        }
        if let Some(members) = self.any_of.as_ref().or(self.one_of.as_ref()) {
            return members
                .iter()
                .find(|member| member.kinds().is_some_and(|kinds| kinds.contains(&kind)));
        }
        Some(self)
    }

    /// Strips every `required` list recursively (for optional/conditional request reads).
    pub fn without_required(&self) -> Self {
        let mut copy = self.clone();
        copy.required = None;
        if let Some(items) = &copy.items {
            copy.items = Some(Box::new(items.without_required()));
        }
        if let Some(props) = &mut copy.properties {
            for inner in props.values_mut() {
                *inner = inner.without_required();
            }
        }
        for members in [&mut copy.any_of, &mut copy.one_of, &mut copy.all_of]
            .into_iter()
            .flatten()
        {
            for inner in members.iter_mut() {
                *inner = inner.without_required();
            }
        }
        copy
    }
}

/// Validates a JSON value strictly against `schema`, applying declared defaults for absent object fields.
pub fn validate_and_apply_defaults(schema: &JsonSchema, value: Value) -> Result<Value, String> {
    let mut normalized = value;
    normalize_json_in_place(&mut normalized);
    let mut errors = Vec::new();
    validate_node(schema, &mut normalized, "", &mut errors);
    if errors.is_empty() {
        Ok(normalized)
    } else {
        Err(errors.join("; "))
    }
}

/// Validates `value` against `schema`: `type` and `enum`, then `allOf`/`anyOf`/`oneOf`, then
/// the keywords next to them (`properties`, `required`, `additionalProperties`, bounds).
fn validate_node(schema: &JsonSchema, value: &mut Value, path: &str, errors: &mut Vec<String>) {
    if let Some(st) = &schema.schema_type {
        let allowed = st.kinds();
        if !allowed.iter().any(|kind| matches_json_kind(value, kind)) {
            errors.push(format_err(
                path,
                &format!(
                    "expected {}, got {}",
                    allowed.join(" or "),
                    json_kind_name(value)
                ),
            ));
            return;
        }
    }

    if let Some(allowed) = &schema.enum_values
        && !allowed.iter().any(|item| json_strict_eq(value, item))
    {
        errors.push(format_err(path, "value is not in allowed enum"));
    }
    if let Some(only) = &schema.const_value
        && !json_strict_eq(value, only)
    {
        errors.push(format_err(path, &format!("must be {only}")));
    }

    // Keys a matched composition member declares; a sibling `additionalProperties` lets them in.
    let mut known = Vec::new();
    if !validate_compositions(schema, value, path, errors, &mut known) {
        return;
    }

    match value {
        Value::String(text) => validate_string(schema, text, path, errors),
        Value::Number(num) => validate_number(schema, num, path, errors),
        Value::Array(items) => validate_array(schema, items, path, errors),
        Value::Object(map) => validate_object(schema, map, path, errors, &known),
        Value::Null | Value::Bool(_) => {}
    }
}

/// Tries `member` on a copy of `value`: the copy (with the member's defaults) when it matches.
fn try_member(member: &JsonSchema, value: &Value, path: &str) -> Result<Value, Vec<String>> {
    let mut clone = value.clone();
    let mut inner_errors = Vec::new();
    validate_node(member, &mut clone, path, &mut inner_errors);
    if inner_errors.is_empty() {
        Ok(clone)
    } else {
        Err(inner_errors)
    }
}

/// Applies `allOf`, `anyOf` and `oneOf` (each member against the whole value, its defaults
/// kept), adding the property names of the members that matched to `known`. Returns false
/// when a composition failed, so the sibling keywords are not checked on a half-valid value.
fn validate_compositions(
    schema: &JsonSchema,
    value: &mut Value,
    path: &str,
    errors: &mut Vec<String>,
    known: &mut Vec<String>,
) -> bool {
    let before = errors.len();
    for member in schema.all_of.iter().flatten() {
        match try_member(member, value, path) {
            Ok(next) => {
                *value = next;
                known.extend(member_keys(member));
            }
            Err(inner) => errors.extend(inner),
        }
    }
    if let Some(members) = &schema.any_of {
        let found = members
            .iter()
            .find_map(|member| try_member(member, value, path).ok().map(|v| (member, v)));
        match found {
            Some((member, next)) => {
                *value = next;
                known.extend(member_keys(member));
            }
            None => errors.push(format_err(path, "does not match any allowed schema")),
        }
    }
    if let Some(members) = &schema.one_of {
        let matched: Vec<(&JsonSchema, Value)> = members
            .iter()
            .filter_map(|member| try_member(member, value, path).ok().map(|v| (member, v)))
            .collect();
        match matched.as_slice() {
            [(member, next)] => {
                *value = next.clone();
                known.extend(member_keys(member));
            }
            [] => errors.push(format_err(path, "does not match any allowed schema")),
            _ => errors.push(format_err(path, "matches more than one allowed schema")),
        }
    }
    errors.len() == before
}

/// The property names a schema declares, its own and those of its compositions.
fn member_keys(schema: &JsonSchema) -> Vec<String> {
    let mut keys: Vec<String> = schema
        .properties
        .iter()
        .flat_map(|props| props.keys().cloned())
        .collect();
    for members in [&schema.all_of, &schema.any_of, &schema.one_of]
        .into_iter()
        .flatten()
    {
        for member in members {
            keys.extend(member_keys(member));
        }
    }
    keys
}

/// What keeps a text or a number, written as it is in a workflow, out of `schema`: its length,
/// pattern, format or bounds.
pub(crate) fn out_of_bounds(schema: &JsonSchema, value: &Value) -> Option<String> {
    let mut errors = Vec::new();
    match value {
        Value::String(text) => validate_string(schema, text, "", &mut errors),
        Value::Number(number) => validate_number(schema, number, "", &mut errors),
        _ => {}
    }
    (!errors.is_empty()).then(|| errors.join(", "))
}

fn validate_string(schema: &JsonSchema, text: &str, path: &str, errors: &mut Vec<String>) {
    let char_len = text.chars().count();
    if let Some(min) = schema.min_length
        && char_len < min
    {
        errors.push(format_err(path, &format!("must have length >= {min}")));
    }
    if let Some(max) = schema.max_length
        && char_len > max
    {
        errors.push(format_err(path, &format!("must have length <= {max}")));
    }
    if let Some(pat) = &schema.pattern
        && let Ok(re) = Regex::new(pat)
        && !re.is_match(text)
    {
        errors.push(format_err(path, &format!("must match pattern {pat}")));
    }
    if let Some(problem) = schema
        .format
        .as_deref()
        .and_then(|f| crate::schema_format::problem(f, text))
    {
        errors.push(format_err(path, problem));
    }
}

fn validate_number(schema: &JsonSchema, num: &Number, path: &str, errors: &mut Vec<String>) {
    let Some(val) = num.as_f64() else {
        return;
    };
    if let Some(min) = schema.minimum
        && val < min
    {
        errors.push(format_err(path, &format!("must be >= {min}")));
    }
    if let Some(max) = schema.maximum
        && val > max
    {
        errors.push(format_err(path, &format!("must be <= {max}")));
    }
    if let Some(ex_min) = schema.exclusive_minimum
        && val <= ex_min
    {
        errors.push(format_err(path, &format!("must be > {ex_min}")));
    }
    if let Some(ex_max) = schema.exclusive_maximum
        && val >= ex_max
    {
        errors.push(format_err(path, &format!("must be < {ex_max}")));
    }
}

fn validate_array(schema: &JsonSchema, items: &mut [Value], path: &str, errors: &mut Vec<String>) {
    if let Some(min) = schema.min_items
        && items.len() < min
    {
        errors.push(format_err(path, &format!("must have at least {min} items")));
    }
    if let Some(max) = schema.max_items
        && items.len() > max
    {
        errors.push(format_err(path, &format!("must have at most {max} items")));
    }
    if schema.unique_items == Some(true)
        && let Some(again) =
            (1..items.len()).find(|&i| items[..i].iter().any(|x| json_strict_eq(x, &items[i])))
    {
        errors.push(format_err(
            path,
            &format!("must not repeat an item ([{again}])"),
        ));
    }
    if let Some(item_schema) = &schema.items {
        for (idx, item) in items.iter_mut().enumerate() {
            let child = format!("{path}[{idx}]");
            validate_node(item_schema, item, &child, errors);
        }
    }
}

fn validate_object(
    schema: &JsonSchema,
    map: &mut Map<String, Value>,
    path: &str,
    errors: &mut Vec<String>,
    composed: &[String],
) {
    if let Some(min) = schema.min_properties
        && map.len() < min
    {
        errors.push(format_err(
            path,
            &format!("must have at least {min} properties"),
        ));
    }
    if let Some(max) = schema.max_properties
        && map.len() > max
    {
        errors.push(format_err(
            path,
            &format!("must have at most {max} properties"),
        ));
    }
    if let Some(props) = &schema.properties {
        for (key, prop_schema) in props {
            if !map.contains_key(key)
                && let Some(default) = &prop_schema.default
            {
                map.insert(key.clone(), normalize_json_value(default));
            }
        }
        for (key, prop_schema) in props {
            if let Some(val) = map.get_mut(key) {
                let child = join_path(path, key);
                validate_node(prop_schema, val, &child, errors);
            }
        }
    }

    if let Some(required) = &schema.required {
        for key in required {
            if !map.contains_key(key) {
                errors.push(format_err(&join_path(path, key), "is required"));
            }
        }
    }

    if let Some(add) = &schema.additional_properties {
        let known = schema.properties.as_ref();
        let extra_keys: Vec<String> = map
            .keys()
            .filter(|k| known.is_none_or(|p| !p.contains_key(*k)) && !composed.contains(*k))
            .cloned()
            .collect();
        for key in extra_keys {
            match add {
                AdditionalProperties::Bool(false) => {
                    errors.push(format_err(&join_path(path, &key), "is not allowed"));
                }
                AdditionalProperties::Bool(true) => {}
                AdditionalProperties::Schema(extra_schema) => {
                    if let Some(val) = map.get_mut(&key) {
                        let child = join_path(path, &key);
                        validate_node(extra_schema, val, &child, errors);
                    }
                }
            }
        }
    }
}

fn join_path(base: &str, key: &str) -> String {
    if base.is_empty() {
        key.to_owned()
    } else {
        format!("{base}.{key}")
    }
}

fn format_err(path: &str, msg: &str) -> String {
    if path.is_empty() {
        msg.to_owned()
    } else {
        format!("{path}: {msg}")
    }
}

/// Checks strict JSON kind semantics (`3.0` is an integer, `"5"` is not a number, `1` is not bool).
pub fn matches_json_kind(value: &Value, kind: &str) -> bool {
    match (value, kind) {
        (Value::Null, "null")
        | (Value::Bool(_), "boolean")
        | (Value::String(_), "string")
        | (Value::Array(_), "array")
        | (Value::Object(_), "object")
        | (Value::Number(_), "number") => true,
        (Value::Number(num), "integer") => is_whole_json_number(num),
        _ => false,
    }
}

pub fn is_whole_json_number(num: &Number) -> bool {
    if num.is_i64() || num.is_u64() {
        return true;
    }
    num.as_f64()
        .is_some_and(|val| val.is_finite() && val.fract() == 0.0)
}

pub fn json_kind_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if is_whole_json_number(n) => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Traverses nested JSON along `path` (a list by its position, `items.0`), returning `None` if any
/// segment is absent.
pub fn dig_json<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut cur = value;
    for field in path {
        cur = match cur {
            Value::Array(items) => items.get(field.parse::<usize>().ok()?)?,
            _ => cur.as_object()?.get(field)?,
        };
    }
    Some(cur)
}

/// Strict JSON equality matching ECMAScript/PATTERN.md (`1 == 1.0`, `1 != true`, `"1" != 1`).
pub fn json_strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => match (na.as_f64(), nb.as_f64()) {
            (Some(fa), Some(fb)) => fa == fb,
            _ => na == nb,
        },
        (Value::Array(la), Value::Array(lb)) => {
            la.len() == lb.len() && la.iter().zip(lb).all(|(x, y)| json_strict_eq(x, y))
        }
        (Value::Object(ma), Value::Object(mb)) => {
            ma.len() == mb.len()
                && ma
                    .iter()
                    .all(|(k, v)| mb.get(k).is_some_and(|ov| json_strict_eq(v, ov)))
        }
        _ => a == b,
    }
}

/// Normalizes whole floating-point JSON numbers (e.g. `2.0`) to integer JSON numbers (`2`).
pub fn normalize_json_value(value: &Value) -> Value {
    let mut copy = value.clone();
    normalize_json_in_place(&mut copy);
    copy
}

/// `normalize_json_value` on a value the caller owns: only whole floats change, nothing is copied.
pub fn normalize_json_in_place(value: &mut Value) {
    match value {
        Value::Number(num) => {
            if let Some(int) = whole_float(num) {
                *num = int;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(normalize_json_in_place),
        Value::Object(map) => map.values_mut().for_each(normalize_json_in_place),
        _ => {}
    }
}

#[allow(clippy::cast_possible_truncation)]
fn whole_float(num: &Number) -> Option<Number> {
    if num.is_i64() || num.is_u64() {
        return None;
    }
    let val = num.as_f64()?;
    (val.is_finite()
        && val.fract() == 0.0
        && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&val))
    .then(|| Number::from(val as i64))
}

/// Formats a JSON value into template text following ECMAScript/JSON rules (`PATTERN.md`).
///
/// Numbers match JS `String(n)`: `2.0` -> `"2"`, `0.000001` -> `"0.000001"`,
/// `1e-7` -> `"1e-7"`, `1e21` -> `"1e+21"`. Objects/arrays render as compact JSON.
pub fn format_json_value(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Bool(flag) => Some(if *flag { "true" } else { "false" }.to_owned()),
        Value::Number(num) => Some(format_json_number(num)),
        Value::Array(_) | Value::Object(_) => {
            serde_json::to_string(&normalize_json_value(value)).ok()
        }
    }
}

/// Formats a JSON number using ECMAScript `Number::toString` notation.
pub fn format_json_number(num: &Number) -> String {
    if let Some(i) = num.as_i64() {
        return i.to_string();
    }
    if let Some(u) = num.as_u64() {
        return u.to_string();
    }
    let Some(val) = num.as_f64() else {
        return num.to_string();
    };
    if val == 0.0 {
        return "0".to_owned();
    }
    let sign = if val.is_sign_negative() { "-" } else { "" };

    // Use `serde_json::to_string` (`zmij` shortest-closest representation) so rounding matches V8/ECMAScript.
    let repr = serde_json::to_string(num).unwrap_or_else(|_| num.to_string());
    let unsigned = repr.strip_prefix('-').unwrap_or(&repr);
    let Some((digits, exp)) = parse_decimal_sci(unsigned) else {
        return repr;
    };

    let k = i32::try_from(digits.len()).unwrap_or(1);
    let n = exp + 1;

    if n > 0 && n <= 21 {
        if k <= n {
            let zeros = usize::try_from(n - k).unwrap_or(0);
            format!("{sign}{digits}{}", "0".repeat(zeros))
        } else {
            let split = usize::try_from(n).unwrap_or(1);
            format!("{sign}{}.{}", &digits[..split], &digits[split..])
        }
    } else if n <= 0 && n > -6 {
        let zeros = usize::try_from(-n).unwrap_or(0);
        format!("{sign}0.{}{digits}", "0".repeat(zeros))
    } else {
        let exp_sign = if exp >= 0 { "+" } else { "-" };
        let exp_abs = exp.unsigned_abs();
        if digits.len() == 1 {
            format!("{sign}{digits}e{exp_sign}{exp_abs}")
        } else {
            format!(
                "{sign}{}.{}e{exp_sign}{exp_abs}",
                &digits[..1],
                &digits[1..]
            )
        }
    }
}

/// Extracts `(significant_digits_without_trailing_zeros, base10_exponent)` from a decimal/sci float string.
fn parse_decimal_sci(unsigned: &str) -> Option<(String, i32)> {
    let (mantissa, explicit_exp) = match unsigned.split_once(['e', 'E']) {
        Some((m, e)) => (m, e.parse::<i32>().ok()?),
        None => (unsigned, 0),
    };
    let dot_pos = mantissa.find('.');
    let raw_digits = mantissa.replace('.', "");
    let first_non_zero = raw_digits.bytes().position(|b| b != b'0')?;
    let trimmed = raw_digits[first_non_zero..].trim_end_matches('0');
    let int_len = i32::try_from(dot_pos.unwrap_or(mantissa.len())).ok()?;
    let lead = i32::try_from(first_non_zero).ok()?;
    let exp = explicit_exp + int_len - 1 - lead;
    Some((trimmed.to_owned(), exp))
}

/// Returns every path that is required all the way down from the root of `schema`.
pub fn required_paths(schema: &JsonSchema) -> Vec<Vec<String>> {
    required_paths_inner(schema, &[])
}

fn required_paths_inner(schema: &JsonSchema, prefix: &[String]) -> Vec<Vec<String>> {
    let Some(required) = &schema.required else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for field in required {
        let mut here = prefix.to_vec();
        here.push(field.clone());
        let deeper = schema
            .properties
            .as_ref()
            .and_then(|props| props.get(field))
            .map(|child| required_paths_inner(child, &here))
            .unwrap_or_default();
        if deeper.is_empty() {
            out.push(here);
        } else {
            out.extend(deeper);
        }
    }
    out
}

/// Coerces text values in `query`, `params`, and `headers` to the types expected by `request_shape`.
pub fn coerce_request(given: &Value, request_shape: Option<&JsonSchema>) -> Map<String, Value> {
    let mut request = Map::new();
    request.insert("body".to_owned(), Value::Object(Map::new()));
    request.insert("query".to_owned(), Value::Object(Map::new()));
    request.insert("params".to_owned(), Value::Object(Map::new()));
    request.insert("headers".to_owned(), Value::Object(Map::new()));

    if let Value::Object(obj) = given {
        for (k, v) in obj {
            request.insert(k.clone(), v.clone());
        }
    }

    let Some(shape) = request_shape else {
        return request;
    };

    for part in ["query", "params", "headers"] {
        if let (Some(wanted), Some(values)) = (
            shape.properties.as_ref().and_then(|p| p.get(part)),
            request.get_mut(part),
        ) {
            coerce_text_fields(values, wanted);
        }
    }
    request
}

/// Turns the text values of an object (a query string) into the integer, number or boolean its
/// schema's properties declare; a value that does not parse stays text, for validation to refuse.
/// [`validate_and_apply_defaults`] with each problem as a field path (`address.city`, `""` for
/// the value itself) and its message.
pub fn validate_fields(schema: &JsonSchema, value: Value) -> Result<Value, Vec<(String, String)>> {
    let mut normalized = value;
    normalize_json_in_place(&mut normalized);
    let mut errors = Vec::new();
    validate_node(schema, &mut normalized, "", &mut errors);
    if errors.is_empty() {
        return Ok(normalized);
    }
    Err(errors
        .into_iter()
        .map(|line| match line.split_once(": ") {
            Some((path, msg)) if !path.is_empty() && !path.contains(' ') => {
                (path.to_owned(), msg.to_owned())
            }
            _ => (String::new(), line),
        })
        .collect())
}

/// A form's text fields as its body schema types them: `"3"` for an integer is 3. An empty input
/// (`""`) for a field `""` cannot be (not text, or text with a `format` such as a date) means
/// "no value": `null` when the field's schema admits null, so an edit form can clear it, else
/// left out, as if the form never sent it (a required one is then reported missing).
pub fn coerce_form_fields(values: &mut Value, schema: &JsonSchema) {
    if let (Value::Object(map), Some(wanted)) = (&mut *values, &schema.properties) {
        map.retain(|key, val| {
            let Some(field) = wanted.get(key).filter(|_| val.as_str() == Some("")) else {
                return true;
            };
            let kinds = field.schema_type.as_ref().map(SchemaType::kinds);
            let plain_text =
                field.format.is_none() && kinds.as_ref().is_none_or(|k| k.contains(&"string"));
            if plain_text {
                return true;
            }
            let nullable = kinds.is_some_and(|k| k.contains(&"null"));
            if nullable {
                *val = Value::Null;
            }
            nullable
        });
    }
    coerce_text_fields(values, schema);
}

pub fn coerce_text_fields(values: &mut Value, schema: &JsonSchema) {
    let (Value::Object(values), Some(wanted)) = (values, &schema.properties) else {
        return;
    };
    for (key, field_schema) in wanted {
        if let Some(val) = values.get_mut(key) {
            *val = coerce_text_value(val, Some(field_schema));
        }
    }
}

/// The type a text value is coerced to: the schema's one type, or the one beside `null`.
fn text_target(shape: &JsonSchema) -> Option<&str> {
    let kinds = shape.schema_type.as_ref()?.kinds();
    match kinds.as_slice() {
        [one] | [one, "null"] | ["null", one] => Some(*one),
        _ => None,
    }
}

fn coerce_text_value(value: &Value, shape: Option<&JsonSchema>) -> Value {
    let kind = shape.and_then(text_target);
    // `null` is no list of one: a field that admits it keeps it, another refuses it as null.
    if kind == Some("array") && !value.is_null() {
        let item_shape = shape.and_then(|s| s.items.as_deref());
        let items = match value {
            Value::Array(list) => list.clone(),
            single => vec![single.clone()],
        };
        return Value::Array(
            items
                .iter()
                .map(|one| coerce_text_value(one, item_shape))
                .collect(),
        );
    }
    let Value::String(text) = value else {
        return value.clone();
    };
    if matches!(kind, Some("integer" | "number"))
        && let Some(parsed) = parse_js_number(text)
    {
        return parsed;
    }
    if kind == Some("boolean") {
        if text == "true" {
            return Value::Bool(true);
        }
        if text == "false" {
            return Value::Bool(false);
        }
    }
    value.clone()
}

/// Parses a string using ECMAScript `Number(str)` rules (`0x`, `0b`, `0o`, decimal, leading `+`).
fn parse_js_number(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let radix_val = if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| u64::from_str_radix(hex, 16).ok())
            .flatten()
    } else if let Some(bin) = trimmed
        .strip_prefix("0b")
        .or_else(|| trimmed.strip_prefix("0B"))
    {
        (!bin.is_empty() && bin.bytes().all(|b| matches!(b, b'0' | b'1')))
            .then(|| u64::from_str_radix(bin, 2).ok())
            .flatten()
    } else if let Some(oct) = trimmed
        .strip_prefix("0o")
        .or_else(|| trimmed.strip_prefix("0O"))
    {
        (!oct.is_empty() && oct.bytes().all(|b| matches!(b, b'0'..=b'7')))
            .then(|| u64::from_str_radix(oct, 8).ok())
            .flatten()
    } else {
        None
    };
    if let Some(int_val) = radix_val {
        return Some(Value::Number(Number::from(int_val)));
    }
    let parsed = trimmed.parse::<f64>().ok()?;
    if !parsed.is_finite() {
        return None;
    }
    Number::from_f64(parsed).map(|num| Value::Number(whole_float(&num).unwrap_or(num)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        JsonSchema, bad_patterns, normalize_json_in_place, normalize_json_value,
        unchecked_keywords, validate_and_apply_defaults,
    };

    fn schema(raw: serde_json::Value) -> JsonSchema {
        serde_json::from_value(raw).unwrap_or_default()
    }

    #[test]
    fn a_null_list_stays_null_and_one_value_becomes_a_list() {
        let body = schema(json!({
            "type": "object",
            "properties": {
                "labels": { "type": ["array", "null"], "items": { "type": "string" } },
                "ids": { "type": "array", "items": { "type": "integer" } }
            }
        }));
        let mut values = json!({ "labels": null, "ids": "3" });
        super::coerce_form_fields(&mut values, &body);
        assert_eq!(values, json!({ "labels": null, "ids": [3] }));
        assert!(validate_and_apply_defaults(&body, values).is_ok());
    }

    // BLOK-169: an edit form left an optional number empty and the old value stayed: `""` was
    // dropped, so the update never saw the field cleared.
    #[test]
    fn an_empty_form_input_clears_a_nullable_field_and_drops_another() {
        let body = schema(json!({
            "type": "object",
            "properties": {
                "amount": { "type": ["number", "null"] },
                "count": { "type": ["null", "integer"] },
                "done": { "type": ["boolean", "null"] },
                "due": { "type": ["string", "null"], "format": "date" },
                "notes": { "type": ["string", "null"] },
                "title": { "type": "string" },
                "qty": { "type": "integer" },
                "at": { "type": "string", "format": "date" }
            }
        }));
        let mut empty = json!({ "amount": "", "count": "", "done": "", "due": "", "notes": "",
            "title": "", "qty": "", "at": "" });
        super::coerce_form_fields(&mut empty, &body);
        assert_eq!(
            empty,
            json!({ "amount": null, "count": null, "done": null, "due": null, "notes": "",
                "title": "" })
        );
        let mut filled = json!({ "amount": "2.5", "count": "3", "done": "true", "qty": "4",
            "due": "2026-12-21" });
        super::coerce_form_fields(&mut filled, &body);
        assert_eq!(
            filled,
            json!({ "amount": 2.5, "count": 3, "done": true, "qty": 4, "due": "2026-12-21" })
        );
    }

    // CORE-47: the keywords next to a top-level `anyOf` were skipped, so input outside the
    // contract passed.
    #[test]
    fn keywords_next_to_any_of_are_applied() {
        let contract = schema(json!({
            "type": "object",
            "properties": { "amount": { "type": "integer" }, "pix": { "type": "string" },
                            "card": { "type": "string" }, "currency": { "type": "string", "default": "BRL" } },
            "required": ["amount"],
            "additionalProperties": false,
            "anyOf": [ { "required": ["pix"] }, { "required": ["card"] } ]
        }));
        let ok = validate_and_apply_defaults(&contract, json!({ "amount": 5, "pix": "k" }));
        assert_eq!(
            ok,
            Ok(json!({ "amount": 5, "pix": "k", "currency": "BRL" }))
        );
        let no_amount = validate_and_apply_defaults(&contract, json!({ "pix": "k" }));
        assert_eq!(no_amount, Err("amount: is required".to_owned()));
        let extra =
            validate_and_apply_defaults(&contract, json!({ "amount": 5, "pix": "k", "x": 1 }));
        assert_eq!(extra, Err("x: is not allowed".to_owned()));
        let wrong = validate_and_apply_defaults(&contract, json!({ "amount": "5", "card": "c" }));
        assert_eq!(
            wrong,
            Err("amount: expected integer, got string".to_owned())
        );
        let neither = validate_and_apply_defaults(&contract, json!({ "amount": 5 }));
        assert_eq!(neither, Err("does not match any allowed schema".to_owned()));
    }

    #[test]
    fn one_of_wants_exactly_one_member_and_all_of_every_member() {
        let one = schema(json!({
            "type": "object",
            "oneOf": [ { "required": ["pix"] }, { "required": ["card"] } ]
        }));
        assert!(validate_and_apply_defaults(&one, json!({ "pix": "k" })).is_ok());
        assert_eq!(
            validate_and_apply_defaults(&one, json!({ "pix": "k", "card": "c" })),
            Err("matches more than one allowed schema".to_owned())
        );
        let all = schema(json!({
            "allOf": [
                { "type": "object", "properties": { "a": { "type": "string" } }, "required": ["a"] },
                { "properties": { "b": { "type": "integer", "default": 1 } } }
            ],
            "additionalProperties": false
        }));
        assert_eq!(
            validate_and_apply_defaults(&all, json!({ "a": "x" })),
            Ok(json!({ "a": "x", "b": 1 }))
        );
        assert_eq!(
            validate_and_apply_defaults(&all, json!({ "b": 2 })),
            Err("a: is required".to_owned())
        );
        assert_eq!(
            validate_and_apply_defaults(&all, json!({ "a": "x", "c": 0 })),
            Err("c: is not allowed".to_owned())
        );
    }

    #[test]
    fn compositions_apply_at_every_level() {
        let nested = schema(json!({
            "type": "object",
            "properties": { "payer": {
                "type": "object",
                "properties": { "doc": { "type": "string" } },
                "required": ["doc"],
                "anyOf": [ { "properties": { "doc": { "minLength": 11 } } } ]
            } }
        }));
        assert_eq!(
            validate_and_apply_defaults(&nested, json!({ "payer": {} })),
            Err("payer.doc: is required".to_owned())
        );
        assert_eq!(
            validate_and_apply_defaults(&nested, json!({ "payer": { "doc": "123" } })),
            Err("payer: does not match any allowed schema".to_owned())
        );
        assert!(
            validate_and_apply_defaults(&nested, json!({ "payer": { "doc": "12345678901" } }))
                .is_ok()
        );
    }

    #[test]
    fn whole_floats_become_integers_and_nothing_else_changes() {
        let mut value = json!({ "a": 2.0, "b": [1.5, 3.0, "4.0"], "c": { "d": -4.0 }, "e": 7 });
        normalize_json_in_place(&mut value);
        assert_eq!(
            value.to_string(),
            r#"{"a":2,"b":[1.5,3,"4.0"],"c":{"d":-4},"e":7}"#
        );
        // Past 2^53 a float is not a safe integer, so it stays a float.
        assert_eq!(normalize_json_value(&json!(1e300)).to_string(), "1e+300");
    }

    // BLOK-141: `const` was not read, so a `oneOf` of `const` branches matched every branch.
    #[test]
    fn const_holds_one_value_and_tells_one_of_branches_apart() {
        let kind = schema(json!({
            "oneOf": [
                { "const": "pix", "description": "Pix" },
                { "const": "card" },
                { "const": null }
            ]
        }));
        for ok in [json!("pix"), json!("card"), json!(null)] {
            assert_eq!(validate_and_apply_defaults(&kind, ok.clone()), Ok(ok));
        }
        assert_eq!(
            validate_and_apply_defaults(&kind, json!("boleto")),
            Err("does not match any allowed schema".to_owned())
        );
        let one = schema(json!({ "type": "integer", "const": 1 }));
        assert!(validate_and_apply_defaults(&one, json!(1.0)).is_ok());
        assert_eq!(
            validate_and_apply_defaults(&one, json!(2)),
            Err("must be 1".to_owned())
        );
        assert_eq!(kind.kinds(), Some(vec!["string", "null"]));
    }

    // BLOK-141: the keywords the catalog's contracts use beyond `const` are checked too.
    #[test]
    fn unique_items_and_property_counts_are_checked() {
        let tags = schema(json!({ "type": "array", "uniqueItems": true }));
        assert!(validate_and_apply_defaults(&tags, json!([1, "1", 2])).is_ok());
        assert_eq!(
            validate_and_apply_defaults(&tags, json!([{ "a": 1 }, { "a": 1.0 }])),
            Err("must not repeat an item ([1])".to_owned())
        );
        let meta = schema(json!({ "type": "object", "minProperties": 1, "maxProperties": 2 }));
        assert!(validate_and_apply_defaults(&meta, json!({ "a": 1 })).is_ok());
        assert_eq!(
            validate_and_apply_defaults(&meta, json!({})),
            Err("must have at least 1 properties".to_owned())
        );
        assert_eq!(
            validate_and_apply_defaults(&meta, json!({ "a": 1, "b": 2, "c": 3 })),
            Err("must have at most 2 properties".to_owned())
        );
    }

    // BLOK-141: a keyword the validator does not check is named, not silently ignored.
    #[test]
    fn keywords_the_validator_does_not_check_are_named() {
        let raw = json!({
            "type": "object", "title": "Order", "x-ui": "card",
            "properties": {
                "kind": { "const": "a", "not": { "const": "b" } },
                "list": { "type": "array", "items": { "type": "string", "contains": {} } }
            },
            "oneOf": [ { "if": {} } ]
        });
        assert_eq!(
            unchecked_keywords(&raw),
            [
                "oneOf[0]: \"if\"",
                "properties.kind: \"not\"",
                "properties.list.items: \"contains\"",
            ]
        );
        assert_eq!(
            unchecked_keywords(&json!({ "type": "string", "const": "x" })),
            Vec::<String>::new()
        );
    }

    // BLOK-355: a pattern that does not compile was skipped without a word.
    #[test]
    fn patterns_that_do_not_compile_are_named() {
        let raw = json!({
            "type": "object",
            "properties": {
                "ahead": { "type": "string", "pattern": "^(?!no).*$" },
                "broken": { "type": "array", "items": { "type": "string", "pattern": "^a[.*$" } },
                "good": { "type": "string", "pattern": "^p_[0-9]+$" },
                "pattern": { "type": "string" }
            }
        });
        let found = bad_patterns(&raw);
        let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "properties.ahead: \"pattern\" \"^(?!no).*$\"",
                "properties.broken.items: \"pattern\" \"^a[.*$\"",
            ]
        );
        assert!(found[0].1.contains("look-ahead"), "{found:?}");
        assert!(found[1].1.contains("unclosed character class"), "{found:?}");
    }

    // BLOK-150: `"default": null` was read as no default.
    #[test]
    fn a_null_default_is_a_default() {
        let body = schema(json!({
            "type": "object",
            "properties": {
                "note": { "type": ["string", "null"], "default": null },
                "tag": { "type": "string" }
            }
        }));
        assert_eq!(
            validate_and_apply_defaults(&body, json!({})),
            Ok(json!({ "note": null }))
        );
        let note = body.properties.as_ref().and_then(|p| p.get("note"));
        assert_eq!(note.and_then(|n| n.default.clone()), Some(json!(null)));
        let written = serde_json::to_value(&body).unwrap_or_default();
        assert_eq!(written["properties"]["note"]["default"], json!(null));
        assert!(written["properties"]["tag"].get("default").is_none());
    }
}
