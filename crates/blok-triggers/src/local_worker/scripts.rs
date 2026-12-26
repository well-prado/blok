//! The bootstraps the JavaScript and Python workers run (ADR 0019).

pub(super) const JS_WORKER_SCRIPT: &str = r#"
import { writeSync } from "node:fs";
import readline from "node:readline";
import { pathToFileURL } from "node:url";

// An error no request caught leaves the worker in an unknown state: it dies, so the host fails the
// requests in flight with worker_lost and starts a fresh one (Bun would otherwise keep running).
const die = (err) => {
  writeSync(2, `blok worker: uncaught ${err?.stack ?? err}\n`);
  process.exit(1);
};
process.on("uncaughtException", die);
process.on("unhandledRejection", die);

const protoWrite = process.stdout.write.bind(process.stdout);
const frame = (obj) => protoWrite("\x1e" + JSON.stringify(obj) + "\n");
process.stdout.write = process.stderr.write.bind(process.stderr);
console.log = (...args) => process.stderr.write(args.join(" ") + "\n");
console.info = console.log;
console.debug = console.log;
// What the handler said about its error (`err.details`), when it is an object JSON can hold.
const detailsOf = (err) => {
  try {
    const { details } = err;
    if (!details || typeof details !== "object" || Array.isArray(details)) return undefined;
    const text = JSON.stringify(details);
    return Buffer.byteLength(text) <= 65536 ? JSON.parse(text) : undefined;
  } catch {
    return undefined;
  }
};
const cache = new Map();
// Requests run concurrently (ADR 0025): every frame carries its request's id, and the host's
// reply to a ctx.sql or ctx.kv call comes back with the id of the request that made it.
const replies = new Map();

// ctx.sql (ADR 0020) and ctx.kv (ADR 0050): a call frame out, its reply in; one call at a time
// per request.
function callsFor(id) {
  let pending = Promise.resolve();
  const call = (body, pick) => {
    const answer = pending
      .then(() => new Promise((resolve) => {
        replies.set(id, resolve);
        frame({ id, ...body });
      }))
      .then((reply) => {
        if (!reply.ok) throw Object.assign(new Error(reply.message), { code: reply.code });
        return pick(reply);
      });
    pending = answer.catch(() => {});
    return answer;
  };
  const sql = (query, params) => {
    const batch = Array.isArray(query);
    const statements = batch ? query : [{ sql: query, params: params ?? [] }];
    return call({ call: "sql", statements }, (reply) => (batch ? reply.results : reply.results[0]));
  };
  const kvCall = (body) => call({ call: "kv", ...body }, (reply) => reply.value ?? null);
  const kv = {
    get: (key, opts) => kvCall({ op: "get", key, fresh: opts?.fresh === true }),
    set: (key, value, opts) => kvCall({ op: "set", key, value: value ?? null, ttlMs: opts?.ttlMs }),
    del: (key) => kvCall({ op: "del", key }),
    incr: (key, by, opts) => kvCall({ op: "incr", key, by: by ?? 1, ttlMs: opts?.ttlMs }),
    publish: (channel, payload) => kvCall({ op: "publish", channel, payload: payload ?? null }),
  };
  kv.delete = kv.del;
  // ctx.deliver (ADR 0061), for a stream's source: answers once the messages are stored.
  const deliver = (messages, cursor) => call({ call: "deliver", messages, cursor }, (reply) => reply.value);
  // ctx.write (ADR 0071): a piece of the answer, sent to the caller while the node still works.
  const write = (chunk) => call({ call: "write", chunk: chunk ?? null }, () => undefined);
  return { sql, kv, deliver, write, settled: () => pending };
}

async function handle(req) {
  const { sql, kv, deliver, write, settled } = callsFor(req.id);
  try {
    let mod = cache.get(req.module);
    if (!mod) {
      mod = await import(pathToFileURL(req.module).href);
      cache.set(req.module, mod);
    }
    const fn = mod.default ?? mod.execute;
    if (typeof fn !== "function") {
      frame({ id: req.id, ok: false, code: "invalid_handler", message: `Module ${req.module} must export a default or execute(input, ctx) function.` });
      return;
    }
    const output = await fn(req.input, { ...req.ctx, sql, kv, deliver, write: req.ctx.write ? write : undefined });
    await settled();
    frame({ id: req.id, ok: true, output: output ?? {} });
  } catch (err) {
    await settled();
    const code = typeof err?.code === "string" && err.code ? err.code : "node_runtime_error";
    const message = err instanceof Error ? err.message : String(err);
    // A 429's Retry-After, set by the handler on the error it throws: the run waits that long.
    const wait = Number(err?.retryAfterMs);
    frame({ id: req.id, ok: false, code, message, retryAfterMs: wait > 0 ? wait : undefined, details: detailsOf(err) });
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
for await (const line of rl) {
  if (!line.trim()) continue;
  let msg;
  try {
    msg = JSON.parse(line);
  } catch (err) {
    frame({ ok: false, code: "node_runtime_error", message: `invalid request: ${err}` });
    continue;
  }
  if (msg.module === undefined) {
    const resolve = replies.get(msg.id);
    replies.delete(msg.id);
    resolve?.(msg);
    continue;
  }
  handle(msg);
}
"#;

pub(super) const PYTHON_WORKER_SCRIPT: &str = r#"
import importlib.util, json, sys

proto_out = sys.stdout
sys.stdout = sys.stderr
cache = {}

def frame(obj):
    proto_out.write("\x1e" + json.dumps(obj) + "\n")
    proto_out.flush()

# What the handler said about its error (`err.details`), when it is a dict JSON can hold.
def details_of(exc):
    try:
        details = getattr(exc, "details", None)
        if not isinstance(details, dict):
            return None
        text = json.dumps(details, allow_nan=False)
        return json.loads(text) if len(text) <= 65536 else None
    except Exception:
        return None

def load_mod(path):
    mod = cache.get(path)
    if mod is None:
        spec = importlib.util.spec_from_file_location(f"_blok_node_{len(cache)}", path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load Python module at {path}")
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        cache[path] = mod
    return mod

class SqlError(Exception):
    def __init__(self, code, message):
        super().__init__(message)
        self.code = code

def call(body, what):
    frame(body)
    reply_line = sys.stdin.readline()
    if not reply_line:
        raise RuntimeError(f"the Blok host closed the worker during ctx['{what}']")
    reply = json.loads(reply_line)
    if not reply.get("ok"):
        raise SqlError(reply.get("code") or f"{what}_error", reply.get("message") or "")
    return reply

# ctx["sql"] (ADR 0020): a call frame out, one reply line in, while this request holds the worker.
def sql(query, params=None):
    batch = isinstance(query, list)
    statements = query if batch else [{"sql": query, "params": list(params or [])}]
    reply = call({"call": "sql", "statements": statements}, "sql")
    return reply["results"] if batch else reply["results"][0]

# ctx["kv"] (ADR 0050): the host's key-value store, for effects ["kv"] (["kv.read"]: get only).
class Kv:
    def _op(self, body):
        return call({"call": "kv", **body}, "kv").get("value")
    def get(self, key, fresh=False):
        return self._op({"op": "get", "key": key, "fresh": bool(fresh)})
    def set(self, key, value, ttl_ms=None):
        return self._op({"op": "set", "key": key, "value": value, "ttlMs": ttl_ms})
    def delete(self, key):
        return self._op({"op": "del", "key": key})
    def incr(self, key, by=1, ttl_ms=None):
        return self._op({"op": "incr", "key": key, "by": by, "ttlMs": ttl_ms})
    def publish(self, channel, payload=None):
        return self._op({"op": "publish", "channel": channel, "payload": payload})
    # A string key, so ctx["kv"]["get"] reads like ctx["sql"] does.
    def __getitem__(self, name):
        return getattr(self, name)

kv = Kv()

# ctx["deliver"] (ADR 0061), for a stream's source: answers once the messages are stored.
def deliver(messages, cursor=None):
    return call({"call": "deliver", "messages": messages, "cursor": cursor}, "deliver").get("value")

# ctx["write"] (ADR 0071): a piece of the answer, sent to the caller while the node still works.
def write(chunk):
    call({"call": "write", "chunk": chunk}, "write")

while True:
    line = sys.stdin.readline()
    if not line:
        break
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        mod = load_mod(req["module"])
        fn = getattr(mod, "execute", None) or getattr(mod, "run", None)
        if not callable(fn):
            frame({"ok": False, "code": "invalid_handler", "message": f"Module {req['module']} must define execute(input, ctx)."})
            continue
        out = fn(req["input"], {**req["ctx"], "sql": sql, "kv": kv, "deliver": deliver, "write": write if req["ctx"].get("write") else None})
        frame({"ok": True, "output": out if out is not None else {}})
    except Exception as exc:
        code = getattr(exc, "code", None)
        if not isinstance(code, str) or not code:
            code = "node_runtime_error"
        wait = getattr(exc, "retry_after_ms", None)
        failed = {"ok": False, "code": code, "message": str(exc)}
        if isinstance(wait, (int, float)) and not isinstance(wait, bool) and wait > 0:
            failed["retryAfterMs"] = wait
        details = details_of(exc)
        if details is not None:
            failed["details"] = details
        frame(failed)
"#;
