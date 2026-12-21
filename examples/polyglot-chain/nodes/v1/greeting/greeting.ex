defmodule Nodes.Order.Greeting do
  def execute(%{"customer" => customer, "points" => points}, _ctx) do
    [first | _] = String.split(customer)
    %{"text" => "Thank you, #{first}! You earned #{points} points."}
  end
end
