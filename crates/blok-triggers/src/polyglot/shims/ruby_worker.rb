require "json"
require "monitor"

# Blok persistent Ruby worker: NDJSON requests on stdin, "\x1e"-framed responses on the original stdout.
proto = STDOUT.dup
proto.sync = true
# The frames are UTF-8, whatever the locale of the machine says.
Encoding.default_external = Encoding::UTF_8
STDIN.set_encoding(Encoding::UTF_8)
proto.set_encoding(Encoding::UTF_8)
STDOUT.reopen(STDERR)

# The gems the handlers declare (ADR 0042): Bundler's standalone setup puts the locked gems,
# and only those, on the load path, so no Bundler is needed at run time.
require ARGV[0] if ARGV[0] && !ARGV[0].empty?

# Business errors: raise BlokError.new("declared_code", "message"). A retryable one can say how long
# the service asked to wait (a 429's Retry-After): BlokError.new("rate_limited", "busy", retry_after_ms: 7000).
# `details:`, a Hash of up to 64 KiB, is what the workflow reads as ${error.details}; never a secret.
class BlokError < StandardError
  attr_reader :code, :retry_after_ms, :details

  def initialize(code, message = nil, retry_after_ms: nil, details: nil)
    @code = code.to_s
    @retry_after_ms = retry_after_ms
    @details = details
    super(message || @code)
  end
end

# The files a handler takes with require_relative are read into its own module, like the handler: two
# nodes may each have a helper.rb with the same names in it (BLOK-658). A file that opens a class
# Ruby or a gem already has is loaded for the whole process, as Ruby does.
module BlokFiles
  def self.read(mod, path)
    source = File.read(path)
    opened = source.scan(/^(?:class|module)\s+([A-Z]\w*)/).flatten
    return require(path) if opened.any? { |name| Object.const_defined?(name) }
    mod.module_eval(source, path)
    true
  end

  def self.into(mod)
    seen = {}
    mod.define_singleton_method(:require_relative) do |name|
      path = File.expand_path(name, File.dirname(caller_locations(1, 1).first.path))
      path += ".rb" unless path.end_with?(".rb")
      next Kernel.require(path) unless File.file?(path)
      next false if seen[path]
      seen[path] = true
      BlokFiles.read(mod, path)
    end
  end
end

handlers = {}
load_handler = lambda do |path|
  handlers[path] ||= begin
    mod = Module.new
    BlokFiles.into(mod)
    mod.module_eval(File.read(path), path)
    target = Object.new
    target.extend(mod)
    unless target.respond_to?(:execute)
      raise BlokError.new("invalid_handler", "#{path} must define execute(input, ctx)")
    end
    target
  end
end

write_frame = lambda do |payload|
  proto.write("\x1e" + JSON.generate(payload) + "\n")
end

# What a handler says (ADR 0072): ctx["log"], ctx["metrics"] and what it prints leave as frames no
# reply answers, with the id of the request that said it, so the host knows the run of each line.
class BlokSaying
  attr_accessor :request

  def initialize(proto)
    @proto = proto
    @lock = Monitor.new
  end

  def log(level, message, fields = nil, printed: false)
    line = { "call" => "log", "level" => level, "message" => text(message), "fields" => fields_of(fields) }
    line["printed"] = true if printed
    tell(line)
  end

  def metric(kind, name, value, labels)
    value = value.is_a?(Numeric) && value.to_f.finite? ? value.to_f : nil
    tell({ "call" => "metric", "kind" => kind, "name" => name.to_s, "value" => value, "labels" => fields_of(labels) })
  end

  private

  def text(value)
    value.to_s.dup.force_encoding(Encoding::UTF_8).scrub[0, 65_536]
  end

  def fields_of(fields)
    return nil if fields.nil?
    JSON.parse(JSON.generate(fields.is_a?(Hash) ? fields : { "value" => fields }))
  rescue StandardError
    { "fields" => text(fields.inspect) }
  end

  def tell(line)
    line["id"] = @request if @request
    text = "\x1e" + JSON.generate(line) + "\n"
    @lock.synchronize { @proto.write(text) }
  end
end

# ctx["log"].info("charged", cents: 990)
class BlokLog
  def initialize(saying)
    @saying = saying
  end

  %w[debug info warn error].each do |level|
    define_method(level) do |message, fields = nil|
      @saying.log(level, message, fields)
      nil
    end
  end
end

# ctx["metrics"].count("orders_paid", 1, plan: "pro"); a time is in milliseconds.
class BlokMetrics
  def initialize(saying)
    @saying = saying
  end

  def count(name, value = 1, labels = nil)
    @saying.metric("count", name, value, labels)
  end

  def gauge(name, value, labels = nil)
    @saying.metric("gauge", name, value, labels)
  end

  def time(name, value, labels = nil)
    @saying.metric("time", name, value, labels)
  end
end

# $stdout and $stderr of the handlers: a line printed while a request runs is one of its lines.
class BlokPrinted < IO
  def initialize(saying)
    super(STDERR.fileno, "w", autoclose: false)
    self.sync = true
    @saying = saying
    @text = +""
  end

  def write(*parts)
    return super unless @saying.request
    text = parts.join
    @text << text.dup.force_encoding(@text.encoding)
    finish if @text.end_with?("\n") || @text.bytesize > 65_536
    text.bytesize
  end

  def finish
    text = @text.chomp
    @text = +""
    @saying.log("info", text, printed: true) unless text.empty?
  end
end

saying = BlokSaying.new(proto)
printed = [BlokPrinted.new(saying), BlokPrinted.new(saying)]
$stdout, $stderr = printed
said = { "log" => BlokLog.new(saying), "metrics" => BlokMetrics.new(saying) }

# An error's details, when it is a Hash JSON can hold.
details_of = lambda do |error|
  details = error.respond_to?(:details) ? error.details : nil
  details.is_a?(Hash) ? JSON.parse(JSON.generate(details)) : nil
rescue StandardError
  nil
end

# A call to the host: its frame out, one reply line in, while this request holds the worker. `failed`
# is the code of an answer that never came.
ask = lambda do |call, failed|
  write_frame.call(call)
  line = STDIN.gets or raise BlokError.new(failed, "the Blok host closed the worker during ctx[\"#{call["call"]}\"]")
  reply = JSON.parse(line)
  raise BlokError.new(reply["code"] || failed, reply["message"]) unless reply["ok"]
  reply
end

# ctx["kv"] (ADR 0050): the host's key-value store, for effects ["kv"] (["kv.read"]: get only).
# ctx["kv"].set("seen", { "n" => 1 }, ttl_ms: 60_000); ctx["kv"].incr("hits") -> 1
class BlokKv
  def initialize(ask)
    @ask = ask
  end

  def get(key, fresh: false)
    op("get", "key" => key.to_s, "fresh" => fresh ? true : false)
  end

  def set(key, value, ttl_ms: nil)
    op("set", "key" => key.to_s, "value" => value, "ttlMs" => ttl_ms)
  end

  def delete(key)
    op("del", "key" => key.to_s)
  end
  alias del delete

  def incr(key, by = 1, ttl_ms: nil)
    op("incr", "key" => key.to_s, "by" => by, "ttlMs" => ttl_ms)
  end

  def publish(channel, payload = nil)
    op("publish", "channel" => channel.to_s, "payload" => payload)
  end

  private

  def op(name, fields)
    @ask.call({ "call" => "kv", "op" => name, **fields }, "kv_unavailable")["value"]
  rescue JSON::GeneratorError => e
    raise BlokError.new("kv_invalid", "the value is not JSON-encodable: #{e.message}")
  end
end

# ctx["sql"] (ADR 0020): a call frame out, one reply line in, while this request holds the worker.
# ctx["sql"].call(text, params) -> { "rows", "rowsAffected" }; an array of { "sql", "params" } is one transaction.
sql = lambda do |query, params = []|
  batch = query.is_a?(Array)
  statements = batch ? query : [{ "sql" => query, "params" => params || [] }]
  reply = ask.call({ "call" => "sql", "statements" => statements }, "sql_error")
  batch ? reply["results"] : reply["results"][0]
end

# ctx["stopped"].call (BLOK-463): whether the run was asked to stop, or nobody waits for the answer.
stopped = lambda do
  write_frame.call({ "call" => "stopped" })
  line = STDIN.gets
  reply = line ? JSON.parse(line) : {}
  !reply["ok"] || reply["value"] == true
end

kv = BlokKv.new(ask)

STDIN.each_line do |line|
  line = line.strip
  next if line.empty?
  begin
    req = JSON.parse(line)
    saying.request = req["id"]
    ctx = (req["ctx"] || {}).merge("sql" => sql, "kv" => kv, "stopped" => stopped, **said)
    out = load_handler.call(req["module"]).execute(req["input"] || {}, ctx)
    printed.each(&:finish)
    write_frame.call({ "ok" => true, "output" => out.nil? ? {} : out })
  rescue StandardError, ScriptError => e
    code = e.respond_to?(:code) ? e.code : nil
    code = "node_runtime_error" unless code.is_a?(String) && !code.empty?
    frame = { "ok" => false, "code" => code, "message" => e.message }
    wait = e.respond_to?(:retry_after_ms) ? e.retry_after_ms : nil
    frame["retryAfterMs"] = wait if wait.is_a?(Numeric) && wait.positive? && wait.to_f.finite?
    details = details_of.call(e)
    frame["details"] = details if details
    printed.each(&:finish)
    write_frame.call(frame)
  ensure
    saying.request = nil
  end
end
