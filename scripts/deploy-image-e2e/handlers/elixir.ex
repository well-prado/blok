defmodule E2e.Probe do
  def execute(input, ctx) do
    [row] = ctx["sql"].("SELECT CAST($1 AS TEXT) AS lang, version() AS db", [input["lang"]])["rows"]
    # Jason is a Hex package the contract declares (ADR 0042): the round trip proves it loads.
    row |> Jason.encode!() |> Jason.decode!() |> Map.take(["lang", "db"])
  end
end
