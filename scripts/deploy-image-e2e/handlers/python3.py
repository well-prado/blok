from helper import QUERY

def execute(input, ctx):
    row = ctx["sql"](QUERY, [input["lang"]])["rows"][0]
    return {"lang": row["lang"], "db": row["db"]}
