defmodule E2e.Probe do
  def execute(input, ctx) do
    [row] = ctx["sql"].("SELECT CAST($1 AS TEXT) AS lang, version() AS db", [input["lang"]])["rows"]
    # Jason is a Hex package from locks/elixir (ADR 0042).
    %{"lang" => row["lang"], "db" => row["db"], "package" => Jason.encode!(%{"blok" => 3})}
  end
end
