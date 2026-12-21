use serde_json::{json, Value};

pub fn execute(input: Value, _ctx: Value) -> Result<Value, NodeError> {
    let res = sql("SELECT CAST($1 AS TEXT) AS lang, version() AS db", json!([input["lang"]]))?;
    let row = &res["rows"][0];
    // A third-party crate from locks/rust (ADR 0042).
    let id = uuid::Uuid::from_u128(0x67e5_5044_10b1_426f_9247_bb68_0e5f_e0c8);
    Ok(json!({ "lang": row["lang"], "db": row["db"], "package": id.hyphenated().to_string() }))
}
