require "mustermann"

def execute(input, ctx)
  row = ctx["sql"].call("SELECT CAST($1 AS TEXT) AS lang, version() AS db", [input["lang"]])["rows"][0]
  # A gem from locks/ruby/Gemfile.lock (ADR 0042), installed in the image's build stage.
  lang = Mustermann.new("/:lang").params("/#{row["lang"]}")["lang"]
  { "lang" => lang, "db" => row["db"] }
end
