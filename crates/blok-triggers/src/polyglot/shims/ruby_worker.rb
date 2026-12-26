require "json"

# Blok persistent Ruby worker: NDJSON requests on stdin, "\x1e"-framed responses on the original stdout.
proto = STDOUT.dup
proto.sync = true
STDOUT.reopen(STDERR)
$stdout = STDERR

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

handlers = {}
load_handler = lambda do |path|
  handlers[path] ||= begin
    mod = Module.new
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

# An error's details, when it is a Hash JSON can hold.
details_of = lambda do |error|
  details = error.respond_to?(:details) ? error.details : nil
  details.is_a?(Hash) ? JSON.parse(JSON.generate(details)) : nil
rescue StandardError
  nil
end

# ctx["sql"] (ADR 0020): a call frame out, one reply line in, while this request holds the worker.
# ctx["sql"].call(text, params) -> { "rows", "rowsAffected" }; an array of { "sql", "params" } is one transaction.
sql = lambda do |query, params = []|
  batch = query.is_a?(Array)
  write_frame.call({ "call" => "sql", "statements" => batch ? query : [{ "sql" => query, "params" => params || [] }] })
  line = STDIN.gets or raise BlokError.new("sql_error", "the Blok host closed the worker during ctx[\"sql\"]")
  reply = JSON.parse(line)
  raise BlokError.new(reply["code"] || "sql_error", reply["message"]) unless reply["ok"]
  batch ? reply["results"] : reply["results"][0]
end

STDIN.each_line do |line|
  line = line.strip
  next if line.empty?
  begin
    req = JSON.parse(line)
    out = load_handler.call(req["module"]).execute(req["input"] || {}, (req["ctx"] || {}).merge("sql" => sql))
    write_frame.call({ "ok" => true, "output" => out.nil? ? {} : out })
  rescue StandardError, ScriptError => e
    code = e.respond_to?(:code) ? e.code : nil
    code = "node_runtime_error" unless code.is_a?(String) && !code.empty?
    frame = { "ok" => false, "code" => code, "message" => e.message }
    wait = e.respond_to?(:retry_after_ms) ? e.retry_after_ms : nil
    frame["retryAfterMs"] = wait if wait.is_a?(Numeric) && wait.positive? && wait.to_f.finite?
    details = details_of.call(e)
    frame["details"] = details if details
    write_frame.call(frame)
  end
end
