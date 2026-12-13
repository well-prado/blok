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
const cache = new Map();
// Requests run concurrently (ADR 0025): every frame carries its request's id, and the host's
// reply to a ctx.sql call comes back with the id of the request that made it.
const replies = new Map();

// ctx.sql (ADR 0020): a call frame out, its reply in; one call at a time per request.
function sqlFor(id) {
  let pending = Promise.resolve();
  const sql = (query, params) => {
    const batch = Array.isArray(query);
    const statements = batch ? query : [{ sql: query, params: params ?? [] }];
    const call = pending
      .then(() => new Promise((resolve) => {
        replies.set(id, resolve);
        frame({ id, call: "sql", statements });
      }))
      .then((reply) => {
        if (!reply.ok) throw Object.assign(new Error(reply.message), { code: reply.code });
        return batch ? reply.results : reply.results[0];
      });
    pending = call.catch(() => {});
    return call;
  };
  return { sql, settled: () => pending };
}

async function handle(req) {
  const { sql, settled } = sqlFor(req.id);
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
    const output = await fn(req.input, { ...req.ctx, sql });
    await settled();
    frame({ id: req.id, ok: true, output: output ?? {} });
  } catch (err) {
    await settled();
    const code = typeof err?.code === "string" && err.code ? err.code : "node_runtime_error";
    const message = err instanceof Error ? err.message : String(err);
    frame({ id: req.id, ok: false, code, message });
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

# ctx["sql"] (ADR 0020): a call frame out, one reply line in, while this request holds the worker.
def sql(query, params=None):
    batch = isinstance(query, list)
    statements = query if batch else [{"sql": query, "params": list(params or [])}]
    frame({"call": "sql", "statements": statements})
    reply_line = sys.stdin.readline()
    if not reply_line:
        raise RuntimeError("the Blok host closed the worker during ctx['sql']")
    reply = json.loads(reply_line)
    if not reply.get("ok"):
        raise SqlError(reply.get("code") or "sql_error", reply.get("message") or "")
    return reply["results"] if batch else reply["results"][0]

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
        out = fn(req["input"], {**req["ctx"], "sql": sql})
        frame({"ok": True, "output": out if out is not None else {}})
    except Exception as exc:
        code = getattr(exc, "code", None)
        if not isinstance(code, str) or not code:
            code = "node_runtime_error"
        frame({"ok": False, "code": code, "message": str(exc)})
"#;
