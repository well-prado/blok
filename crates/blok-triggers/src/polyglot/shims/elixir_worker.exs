# Blok persistent Elixir worker: NDJSON requests on stdin, "\x1e"-framed responses on stdout.
# A handler file defines a module with execute(input, ctx); raise Blok.Error, code: "...", message: "...".
defmodule Blok.Error do
  defexception [:code, :message]
end

defmodule Blok.Worker do
  def run do
    proto = Process.group_leader()
    :persistent_term.put(:blok_proto, proto)
    # User output (IO.puts) goes to stderr; the protocol keeps the original stdio device.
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
      :eof ->
        :ok

      {:error, _} ->
        :ok

      line ->
        case String.trim(line) do
          "" -> :ok
          trimmed -> IO.binwrite(proto, [<<30>>, encode(handle(trimmed)), "\n"])
        end

        loop(proto)
    end
  end

  defp handle(line) do
    req = JSON.decode!(line)
    mod = load(req["module"])
    ctx = Map.put(req["ctx"] || %{}, "sql", &sql/2)
    out = mod.execute(req["input"] || %{}, ctx)
    %{"ok" => true, "output" => if(is_nil(out), do: %{}, else: out)}
  rescue
    e -> %{"ok" => false, "code" => code_of(e), "message" => Exception.message(e)}
  catch
    kind, reason ->
      %{"ok" => false, "code" => "node_runtime_error", "message" => Exception.format_banner(kind, reason)}
  end

  # ctx["sql"] (ADR 0020): a call frame out, one reply line in, while this request holds the worker.
  # ctx["sql"].(text, params) -> %{"rows" => ..., "rowsAffected" => ...}; a list of
  # %{"sql" => ..., "params" => [...]} (params ignored) is one transaction.
  defp sql(query, params) do
    proto = :persistent_term.get(:blok_proto)
    statements = if is_list(query), do: query, else: [%{"sql" => query, "params" => params || []}]
    IO.binwrite(proto, [<<30>>, JSON.encode!(%{"call" => "sql", "statements" => statements}), "\n"])

    case IO.binread(proto, :line) do
      line when is_binary(line) ->
        case JSON.decode!(line) do
          %{"ok" => true, "results" => results} -> if is_list(query), do: results, else: hd(results)
          reply -> raise Blok.Error, code: reply["code"] || "sql_error", message: reply["message"] || ""
        end

      _ ->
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
