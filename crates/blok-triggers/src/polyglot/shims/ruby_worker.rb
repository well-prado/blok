require "json"

# Blok persistent Ruby worker: NDJSON requests on stdin, "\x1e"-framed responses on the original stdout.
proto = STDOUT.dup
proto.sync = true
STDOUT.reopen(STDERR)
$stdout = STDERR

# Business errors: raise BlokError.new("declared_code", "message").
class BlokError < StandardError
  attr_reader :code

  def initialize(code, message = nil)
    @code = code.to_s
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

STDIN.each_line do |line|
  line = line.strip
  next if line.empty?
  begin
    req = JSON.parse(line)
    out = load_handler.call(req["module"]).execute(req["input"] || {}, req["ctx"] || {})
    write_frame.call({ "ok" => true, "output" => out.nil? ? {} : out })
  rescue StandardError, ScriptError => e
    code = e.respond_to?(:code) ? e.code : nil
    code = "node_runtime_error" unless code.is_a?(String) && !code.empty?
    write_frame.call({ "ok" => false, "code" => code, "message" => e.message })
  end
end
