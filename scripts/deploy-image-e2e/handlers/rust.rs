use serde_json::{json, Value};

pub fn execute(input: Value, _ctx: Value) -> Result<Value, NodeError> {
    let res = sql("SELECT CAST($1 AS TEXT) AS lang, version() AS db", json!([input["lang"]]))?;
    let row = &res["rows"][0];
    Ok(json!({ "lang": row["lang"], "db": row["db"] }))
}
