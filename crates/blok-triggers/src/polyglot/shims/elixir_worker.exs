# Blok persistent Elixir worker: NDJSON requests on stdin, "\x1e"-framed responses on stdout.
# A handler file defines a module with execute(input, ctx); raise Blok.Error, code: "...", message: "...".
defmodule Blok.Error do
  defexception [:code, :message]
end

defmodule Blok.Worker do
  def run do
    proto = Process.group_leader()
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
    out = mod.execute(req["input"] || %{}, req["ctx"] || %{})
    %{"ok" => true, "output" => if(is_nil(out), do: %{}, else: out)}
  rescue
    e -> %{"ok" => false, "code" => code_of(e), "message" => Exception.message(e)}
  catch
    kind, reason ->
      %{"ok" => false, "code" => "node_runtime_error", "message" => Exception.format_banner(kind, reason)}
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
