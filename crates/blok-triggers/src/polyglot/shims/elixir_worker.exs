# Blok persistent Elixir worker: NDJSON requests on stdin, "\x1e"-framed responses on stdout.
# A handler file defines a module with execute(input, ctx); raise Blok.Error, code: "...", message: "...".
# Each request runs in its own process and writes its id in every frame (ADR 0025): the reader
# hands each reply to the process whose call it answers.
defmodule Blok.Error do
  defexception [:code, :message]
end

defmodule Blok do
  @moduledoc """
  `Blok.sql(ctx, "SELECT ... $1", [v])` returns `%{"rows" => ..., "rowsAffected" => ...}`;
  `Blok.sql(ctx, [%{"sql" => ..., "params" => [...]}, ...])` runs the statements in one transaction
  and returns one result each (ADR 0020). It raises `Blok.Error` with the host's code.
  """
  def sql(ctx, query, params \\ []), do: ctx["sql"].(query, params)
end

defmodule Blok.Worker do
  def run do
    proto = Process.group_leader()
    :persistent_term.put(:blok_proto, proto)
    :ets.new(:blok_waiting, [:named_table, :public, :set])
    # User output (IO.puts) goes to stderr; the protocol keeps the original stdio device.
    # Request processes inherit this group leader.
    Process.group_leader(self(), Process.whereis(:standard_error))
    # Compiling a handler loads the Elixir compiler (~250 ms), so the project's handlers are
    # compiled before the first frame; a broken one is reported again when it is called.
    Enum.each(System.argv(), &preload/1)
    loop(proto)
  end

  defp preload(path) do
    load(path)
  rescue
    _ -> :ok
  end

  defp loop(proto) do
    case IO.binread(proto, :line) do
      line when is_binary(line) ->
        case String.trim(line) do
          "" -> :ok
          trimmed -> dispatch(trimmed)
        end

        loop(proto)

      _ ->
        # The host closed stdin: a call still waiting fails.
        for {_id, pid} <- :ets.tab2list(:blok_waiting), do: send(pid, {:blok_reply, :eof})
        :ok
    end
  end

  defp dispatch(line) do
    case JSON.decode(line) do
      {:ok, %{"module" => _} = req} -> start(req)
      {:ok, %{} = reply} -> route(Map.get(reply, "id", 0), line)
      _ -> frame(nil, %{"ok" => false, "code" => "node_runtime_error", "message" => "invalid request"})
    end
  end

  defp route(id, line) do
    case :ets.take(:blok_waiting, id) do
      [{^id, pid}] -> send(pid, {:blok_reply, line})
      _ -> :ok
    end
  end

  # Modules load in the reader, so two requests never compile one file at once.
  defp start(%{"module" => "", "id" => 0}) do
    # The host's probe: each request runs in its own process, so this worker takes many at once.
    frame(0, %{"ok" => false, "code" => "invalid_handler", "message" => "probe"})
  end

  defp start(req) do
    id = req["id"]

    try do
      mod = load(req["module"])
      spawn(fn -> frame(id, handle(id, mod, req)) end)
    rescue
      e -> frame(id, failure(e))
    end
  end

  defp frame(id, payload) do
    payload = if is_nil(id), do: payload, else: Map.put(payload, "id", id)
    # One write per frame: the io server never interleaves two writes.
    IO.binwrite(:persistent_term.get(:blok_proto), [<<30>>, encode(payload), "\n"])
  end

  defp handle(id, mod, req) do
    ctx = Map.put(req["ctx"] || %{}, "sql", fn query, params -> sql(id, query, params) end)
    out = mod.execute(req["input"] || %{}, ctx)
    %{"ok" => true, "output" => if(is_nil(out), do: %{}, else: out)}
  rescue
    e -> failure(e)
  catch
    kind, reason ->
      %{"ok" => false, "code" => "node_runtime_error", "message" => Exception.format_banner(kind, reason)}
  end

  defp failure(e), do: %{"ok" => false, "code" => code_of(e), "message" => Exception.message(e)}

  # ctx["sql"] (ADR 0020): a call frame with the request's id out, the host's reply with that id in.
  # ctx["sql"].(text, params) -> %{"rows" => ..., "rowsAffected" => ...}; a list of
  # %{"sql" => ..., "params" => [...]} (params ignored) is one transaction. Blok.sql calls it.
  defp sql(id, query, params) do
    statements = if is_list(query), do: query, else: [%{"sql" => query, "params" => params || []}]
    call = %{"call" => "sql", "statements" => statements}
    :ets.insert(:blok_waiting, {id || 0, self()})
    frame(id, call)

    receive do
      {:blok_reply, line} when is_binary(line) ->
        case JSON.decode!(line) do
          %{"ok" => true, "results" => results} -> if is_list(query), do: results, else: hd(results)
          reply -> raise Blok.Error, code: reply["code"] || "sql_error", message: reply["message"] || ""
        end

      {:blok_reply, :eof} ->
        raise Blok.Error, code: "sql_error", message: "the Blok host closed the worker during ctx[\"sql\"]"
    end
  end

  defp load(path) do
    case Process.get({:blok_handler, path}) do
      nil ->
        mods = path |> Code.compile_file() |> Enum.map(&elem(&1, 0))

        case Enum.find(mods, &function_exported?(&1, :execute, 2)) do
          nil ->
            raise Blok.Error, code: "invalid_handler", message: "#{path} must define a module with execute(input, ctx)"

          mod ->
            Process.put({:blok_handler, path}, mod)
            mod
        end

      mod ->
        mod
    end
  end

  defp code_of(e) do
    case Map.get(e, :code) do
      code when is_binary(code) and code != "" -> code
      _ -> "node_runtime_error"
    end
  end

  defp encode(payload) do
    JSON.encode!(payload)
  rescue
    e ->
      JSON.encode!(%{
        "ok" => false,
        "code" => "node_runtime_error",
        "message" => "Handler output is not JSON-encodable: " <> Exception.message(e)
      })
  end
end

Blok.Worker.run()
