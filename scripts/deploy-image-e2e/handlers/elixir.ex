defmodule E2e.Probe do
  def execute(input, ctx) do
    [row] = ctx["sql"].("SELECT CAST($1 AS TEXT) AS lang, version() AS db", [input["lang"]])["rows"]
    %{"lang" => row["lang"], "db" => row["db"]}
  end
end
