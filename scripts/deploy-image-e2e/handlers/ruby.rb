def execute(input, ctx)
  row = ctx["sql"].call("SELECT CAST($1 AS TEXT) AS lang, version() AS db", [input["lang"]])["rows"][0]
  { "lang" => row["lang"], "db" => row["db"] }
end
