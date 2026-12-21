def execute(input, ctx):
    ctx["sql"](
        "INSERT INTO receipts (order_id, text) VALUES ($1, $2) ON CONFLICT (order_id) DO NOTHING",
        [input["id"], input["text"]],
    )
    return {"saved": True}
