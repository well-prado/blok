use serde_json::{Value, json};

pub fn execute(input: Value, _ctx: Ctx) -> Result<Value, BlokError> {
    let subtotal = input["subtotalCents"].as_i64().unwrap_or(0);
    let cents = if subtotal >= 10_000 { subtotal / 10 } else { 0 };
    Ok(json!({ "cents": cents, "netCents": subtotal - cents }))
}
