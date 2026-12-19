//! `data/page@1`: one page of a keyset-paginated list. The query before it reads `limit + 1`
//! rows after the cursor (`data/cursor@1` decodes it); this node keeps `limit` of them, says
//! whether there are more, and makes the next page's cursor from the last row's `cursorField`
//! (or fields, for a key like `[created_at, id]`). The cursor is opaque base64url JSON.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node};

pub const ID: &str = "data/page@1";

/// Input `{rows, limit, cursorField?}`; output `{items, hasMore, nextCursor}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Cuts limit+1 query rows to one page and makes the next page's cursor (keyset pagination).",
            "input": { "type": "object", "additionalProperties": false, "required": ["rows", "limit"],
                "properties": {
                    "rows": { "type": "array", "description": "What the query read with LIMIT limit + 1." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000 },
                    "cursorField": { "type": ["string", "array"], "default": "id",
                        "description": "The row field (or fields, in key order) the list is ordered by." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["items", "hasMore", "nextCursor"],
                "properties": {
                    "items": { "type": "array" },
                    "hasMore": { "type": "boolean" },
                    "nextCursor": { "type": ["string", "null"] }
                } },
            "errors": ["cursor_field_missing"],
            "errorMeanings": { "cursor_field_missing": "The last row of the page has no cursorField." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let limit = usize::try_from(int(input, "limit", 1)).unwrap_or(1).max(1);
    let mut items = input
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let has_more = items.len() > limit;
    items.truncate(limit);
    let next = match items.last() {
        Some(last) if has_more => Some(cursor(last, input.get("cursorField"), call)?),
        _ => None,
    };
    Ok(json!({ "items": items, "hasMore": has_more, "nextCursor": next }))
}

fn cursor(row: &Value, field: Option<&Value>, call: &Call<'_>) -> Result<String, BlokError> {
    let pick = |name: &str| {
        row.get(name).cloned().ok_or_else(|| {
            call.fail(
                "cursor_field_missing",
                format!("The page's last row has no \"{name}\"."),
            )
        })
    };
    let key = match field {
        Some(Value::Array(names)) => Value::Array(
            names
                .iter()
                .map(|n| pick(n.as_str().unwrap_or_default()))
                .collect::<Result<_, _>>()?,
        ),
        Some(Value::String(name)) => pick(name)?,
        _ => pick("id")?,
    };
    Ok(URL_SAFE_NO_PAD.encode(key.to_string()))
}
