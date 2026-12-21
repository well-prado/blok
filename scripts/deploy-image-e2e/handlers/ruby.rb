require "mustermann"

def execute(input, ctx)
  row = ctx["sql"].call("SELECT CAST($1 AS TEXT) AS lang, version() AS db", [input["lang"]])["rows"][0]
  # A gem from locks/ruby (ADR 0042).
  ext = Mustermann.new("/:name.:ext").params("/blok.dev")["ext"]
  { "lang" => row["lang"], "db" => row["db"], "package" => ext }
end
