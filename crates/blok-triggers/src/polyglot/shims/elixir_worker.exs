# Blok persistent Elixir worker: NDJSON requests on stdin, "\x1e"-framed responses on stdout.
# A handler file defines a module with execute(input, ctx); raise Blok.Error, code: "...", message: "...".
# Each request runs in its own process and writes its id in every frame (ADR 0025): the reader
# hands each reply to the process whose call it answers.
defmodule Blok.Error do
  # `retry_after_ms`: how long the service asked to wait (a 429's Retry-After), on a retryable error.
  # `details`: a map of up to 64 KiB the workflow reads as ${error.details}; never a secret.
  defexception [:code, :message, :retry_after_ms, :details]
end

defmodule Blok do
  @moduledoc """
  `Blok.sql(ctx, "SELECT ... $1", [v])` returns `%{"rows" => ..., "rowsAffected" => ...}`;
  `Blok.sql(ctx, [%{"sql" => ..., "params" => [...]}, ...])` runs the statements in one transaction
  and returns one result each (ADR 0020). It raises `Blok.Error` with the host's code.
  """
  def sql(ctx, query, params \\ []), do: ctx["sql"].(query, params)

  @doc """
  Whether the run was asked to stop, or nobody waits for the answer (BLOK-463): a handler that works
  long asks between two parts of its work, and may end early.
  """
  def stopped?(ctx), do: is_function(ctx["stopped"], 0) and ctx["stopped"].()
end

defmodule Blok.Log do
  @moduledoc """
  `Blok.Log.info(ctx, "charged", %{cents: 990})`: one line of the log, with the run, the step and
  the trace filled by the host (ADR 0072).
  """
  def debug(ctx, message, fields \\ %{}), do: say(ctx, "debug", message, fields)
  def info(ctx, message, fields \\ %{}), do: say(ctx, "info", message, fields)
  def warn(ctx, message, fields \\ %{}), do: say(ctx, "warn", message, fields)
  def error(ctx, message, fields \\ %{}), do: say(ctx, "error", message, fields)

  defp say(ctx, level, message, fields) do
    text = if is_binary(message), do: message, else: inspect(message)
    tell(ctx, %{"call" => "log", "level" => level, "message" => text, "fields" => fields_of(fields)})
  end

  @doc false
  def tell(ctx, line) do
    case ctx["tell"] do
      tell when is_function(tell, 1) -> tell.(line)
      _ -> :ok
    end
  end

  @doc false
  def fields_of(fields) do
    fields |> Map.new() |> JSON.encode!() |> JSON.decode!()
  rescue
    _ -> %{"fields" => inspect(fields)}
  end
end

defmodule Blok.Metrics do
  @moduledoc """
  `Blok.Metrics.count(ctx, "orders_paid", 1, %{plan: "pro"})`: the app's own metrics, summed on the
  host (ADR 0072). A time is in milliseconds.
  """
  def count(ctx, name, value \\ 1, labels \\ %{}), do: give(ctx, "count", name, value, labels)
  def gauge(ctx, name, value, labels \\ %{}), do: give(ctx, "gauge", name, value, labels)
  def time(ctx, name, value, labels \\ %{}), do: give(ctx, "time", name, value, labels)

  defp give(ctx, kind, name, value, labels) do
    Blok.Log.tell(ctx, %{
      "call" => "metric",
      "kind" => kind,
      "name" => to_string(name),
      "value" => if(is_number(value), do: value),
      "labels" => Blok.Log.fields_of(labels)
    })
  end
end

defmodule Blok.Kv do
  @moduledoc """
  The host's key-value store (ADR 0050), for a node whose contract declares `effects: ["kv"]`
  (`["kv.read"]`: `get` only): `Blok.Kv.set(ctx, "seen", %{"n" => 1}, ttl_ms: 60_000)`. A refused call
  raises `Blok.Error` with the host's code.
  """
  def get(ctx, key, opts \\ []),
    do: op(ctx, %{"op" => "get", "key" => to_string(key), "fresh" => opts[:fresh] == true})

  def set(ctx, key, value, opts \\ []) do
    op(ctx, %{"op" => "set", "key" => to_string(key), "value" => value, "ttlMs" => opts[:ttl_ms]})
    :ok
  end

  def delete(ctx, key) do
    op(ctx, %{"op" => "del", "key" => to_string(key)})
    :ok
  end

  @doc "Adds `by` and returns the new value; the TTL starts with the counter."
  def incr(ctx, key, by \\ 1, opts \\ []),
    do: op(ctx, %{"op" => "incr", "key" => to_string(key), "by" => by, "ttlMs" => opts[:ttl_ms]})

  def publish(ctx, channel, payload \\ nil),
    do: op(ctx, %{"op" => "publish", "channel" => to_string(channel), "payload" => payload})

  defp op(ctx, fields), do: ctx["kv"].(encodable(fields))

  # The frame of a call JSON cannot hold would read as this request's answer.
  defp encodable(fields) do
    fields |> JSON.encode!() |> JSON.decode!()
  rescue
    e -> reraise Blok.Error, [code: "kv_invalid", message: "the value is not JSON-encodable: " <> Exception.message(e)], __STACKTRACE__
  end
end

# Hex packages (ADR 0042): `dir` is .blok/build/elixir, holding deps.json ({"name": "requirement"})
# and mix.lock. Packages install into dir/mix and Hex into dir/archives, so the build and the image
# carry them and a worker loads them offline. Every mode builds the same deps list, so Mix.install
# finds the build's install.
defmodule Blok.Deps do
  def resolve(dir) do
    setup(dir)
    Mix.install(deps(dir))
    [lock] = Path.wildcard(Path.join([dir, "mix", "*", "*", "mix.lock"]), match_dot: true) |> newest()
    File.cp!(lock, Path.join(dir, "mix.lock"))
  end

  def install(dir) do
    setup(dir)
    Mix.install(deps(dir), lockfile: Path.join(dir, "mix.lock"))
    true
  end

  defp setup(dir) do
    System.put_env("MIX_INSTALL_DIR", Path.join(dir, "mix"))
    System.put_env("MIX_ARCHIVES", Path.join(dir, "archives"))
  end

  defp deps(dir) do
    for {name, requirement} <- dir |> Path.join("deps.json") |> File.read!() |> JSON.decode!() |> Enum.sort(),
        do: {String.to_atom(name), requirement}
  end

  defp newest(paths), do: paths |> Enum.sort_by(&File.stat!(&1, time: :posix).mtime, :desc) |> Enum.take(1)
end

# One BEAM runs every Elixir node and has one module of each name: a second file that defines a name
# would replace the first one's code in its node, silently (BLOK-658). It is refused instead.
defmodule Blok.Names do
  def trace(:defmodule, env) do
    file = Path.expand(env.file)

    case :ets.lookup(:blok_modules, env.module) do
      [{_, ^file}] -> :ok
      [{_, other}] -> refuse(env.module, file, other)
      [] -> if Code.ensure_loaded?(env.module), do: refuse(env.module, file, "Elixir, Blok or a package")
    end

    :ets.insert(:blok_modules, {env.module, file})
    :ok
  end

  def trace(_event, _env), do: :ok

  defp refuse(module, file, other) do
    raise Blok.Error,
      code: "invalid_handler",
      message:
        "#{file} defines #{inspect(module)}, which #{other} already defines. Every Elixir node of the project " <>
          "runs in one BEAM: name each module after its node, such as Orders.Total.Rates."
  end
end

defmodule Blok.Worker do
  def run do
    proto = Process.group_leader()
    # The frames are UTF-8 bytes already: a device that is told nothing reads and writes characters,
    # and fails at the first accent (BLOK-653).
    :io.setopts(proto, binary: true, encoding: :latin1)
    :persistent_term.put(:blok_proto, proto)
    :ets.new(:blok_waiting, [:named_table, :public, :set])
    # Each request that runs, and whether it need not go on (BLOK-463).
    :ets.new(:blok_running, [:named_table, :public, :set])
    # User output (IO.puts) goes to stderr; the protocol keeps the original stdio device.
    # Request processes inherit this group leader.
    Process.group_leader(self(), Process.whereis(:standard_error))
    case System.argv() do
      ["--blok-resolve", dir] -> Blok.Deps.resolve(dir)
      ["--blok-install", dir] -> Blok.Deps.install(dir)
      ["--blok-deps", dir | handlers] -> Blok.Deps.install(dir) && serve(proto, handlers)
      handlers -> serve(proto, handlers)
    end
  end

  defp serve(proto, handlers) do
    :ets.new(:blok_modules, [:named_table, :public, :set])
    Code.put_compiler_option(:tracers, [Blok.Names | Code.get_compiler_option(:tracers)])
    # Compiling a handler loads the Elixir compiler (~250 ms), so the project's handlers are
    # compiled before the first frame; a broken one is reported again when it is called.
    Enum.each(handlers, &preload/1)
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
      {:ok, %{"stop" => _, "id" => id}} -> :ets.update_element(:blok_running, id, {2, true})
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
      :ets.insert(:blok_running, {id, false})

      spawn(fn ->
        payload = handle(id, mod, req)
        :ets.delete(:blok_running, id)
        frame(id, payload)
      end)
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
    ctx =
      (req["ctx"] || %{})
      |> Map.put("sql", fn query, params -> sql(id, query, params) end)
      |> Map.put("kv", fn fields -> ask(id, Map.put(fields, "call", "kv"), "kv_unavailable")["value"] end)
      |> Map.put("tell", fn line -> tell(id, line) end)
      |> Map.put("stopped", fn -> :ets.lookup(:blok_running, id) == [{id, true}] end)

    out = mod.execute(req["input"] || %{}, ctx)
    %{"ok" => true, "output" => if(is_nil(out), do: %{}, else: out)}
  rescue
    e -> failure(e)
  catch
    kind, reason ->
      %{"ok" => false, "code" => "node_runtime_error", "message" => Exception.format_banner(kind, reason)}
  end

  # What a handler says never fails it: a line JSON cannot hold is left out.
  defp tell(id, line) do
    line = if is_nil(id), do: line, else: Map.put(line, "id", id)
    IO.binwrite(:persistent_term.get(:blok_proto), [<<30>>, JSON.encode!(line), "\n"])
    :ok
  rescue
    _ -> :ok
  end

  defp failure(e) do
    frame = %{"ok" => false, "code" => code_of(e), "message" => Exception.message(e)}

    frame =
      case Map.get(e, :retry_after_ms) do
        wait when is_number(wait) and wait > 0 -> Map.put(frame, "retryAfterMs", wait)
        _ -> frame
      end

    case details_of(Map.get(e, :details)) do
      nil -> frame
      details -> Map.put(frame, "details", details)
    end
  end

  # An error's details, when it is a map JSON can hold.
  defp details_of(details) when is_map(details) do
    details |> JSON.encode!() |> JSON.decode!()
  rescue
    _ -> nil
  end

  defp details_of(_), do: nil

  # ctx["sql"] (ADR 0020): a call frame with the request's id out, the host's reply with that id in.
  # ctx["sql"].(text, params) -> %{"rows" => ..., "rowsAffected" => ...}; a list of
  # %{"sql" => ..., "params" => [...]} (params ignored) is one transaction. Blok.sql calls it.
  defp sql(id, query, params) do
    statements = if is_list(query), do: query, else: [%{"sql" => query, "params" => params || []}]
    results = ask(id, %{"call" => "sql", "statements" => statements}, "sql_error")["results"]
    if is_list(query), do: results, else: hd(results)
  end

  # A call to the host and its reply; `failed` is the code of an answer that never came.
  defp ask(id, call, failed) do
    :ets.insert(:blok_waiting, {id || 0, self()})
    frame(id, call)

    receive do
      {:blok_reply, line} when is_binary(line) ->
        case JSON.decode!(line) do
          %{"ok" => true} = reply -> reply
          reply -> raise Blok.Error, code: reply["code"] || failed, message: reply["message"] || ""
        end

      {:blok_reply, :eof} ->
        raise Blok.Error, code: failed, message: "the Blok host closed the worker during ctx[\"#{call["call"]}\"]"
    end
  end

  defp load(path) do
    load_handler(path)
  rescue
    e ->
      forget_unfinished(path)
      reraise e, __STACKTRACE__
  end

  # Elixir keeps a file whose Code.require_file failed as one still being read, so the next node or
  # try that requires it would wait for it without end.
  defp forget_unfinished(path) do
    up = path |> Path.split() |> Enum.reverse() |> Enum.drop_while(&(&1 != "nodes"))

    if up != [] do
      root = up |> tl() |> Enum.reverse() |> Path.join() |> String.replace(~r/[\[\]{}*?\\]/, "\\\\\\0")
      Code.unrequire_files(Path.wildcard(root <> "/{nodes,lib}/**/*.{ex,exs}") -- Code.required_files())
    end
  end

  defp load_handler(path) do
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
