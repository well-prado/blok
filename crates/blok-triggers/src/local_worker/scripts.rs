//! The bootstraps the JavaScript and Python workers run (ADR 0019).

pub(super) const JS_WORKER_SCRIPT: &str = r#"
import { AsyncLocalStorage } from "node:async_hooks";
import { writeSync } from "node:fs";
import * as nodeModule from "node:module";
import readline from "node:readline";
import { pathToFileURL } from "node:url";
import { format, inspect } from "node:util";

// An error no request caught leaves the worker in an unknown state: it dies, so the host fails the
// requests in flight with worker_lost and starts a fresh one (Bun would otherwise keep running).
const die = (err) => {
  writeSync(2, `blok worker: uncaught ${err?.stack ?? err}\n`);
  process.exit(1);
};
process.on("uncaughtException", die);
process.on("unhandledRejection", die);

// A node's `import "../lib/client"` names client.ts on Bun and nothing on Node.js: try the same
// names there (BLOK-529). Any Node.js that runs TypeScript by itself has registerHooks.
if (!process.versions.bun && nodeModule.registerHooks) {
  const missing = ["ERR_MODULE_NOT_FOUND", "ERR_UNSUPPORTED_DIR_IMPORT"];
  nodeModule.registerHooks({
    resolve(specifier, context, next) {
      try {
        return next(specifier, context);
      } catch (err) {
        if (!missing.includes(err?.code) || !/^\.\.?(\/|$)/.test(specifier)) throw err;
        for (const end of [".ts", ".mjs", ".js", "/index.ts", "/index.mjs", "/index.js"]) {
          try {
            return next(specifier + end, context);
          } catch (other) {
            if (!missing.includes(other?.code)) throw other;
          }
        }
        throw err;
      }
    },
  });
}

const protoWrite = process.stdout.write.bind(process.stdout);
const frame = (obj) => protoWrite("\x1e" + JSON.stringify(obj) + "\n");
// What a handler says (ADR 0072): ctx.log, ctx.metrics and what it prints leave as frames no reply
// answers, with the id of the request that said it, so the host knows the run of each line.
const saying = new AsyncLocalStorage();
const jsonable = (_, value) => {
  if (value instanceof Error) return { ...value, message: value.message, stack: value.stack };
  return typeof value === "bigint" ? value.toString() : value;
};
const fieldsOf = (fields) => {
  if (fields === undefined || fields === null) return undefined;
  const all = fields instanceof Error ? { error: fields } : typeof fields === "object" && !Array.isArray(fields) ? fields : { value: fields };
  try {
    return JSON.parse(JSON.stringify(all, jsonable));
  } catch {
    return { fields: inspect(all) };
  }
};
// Half a character (a text cut inside an emoji) is no JSON for the host.
const tell = (obj) =>
  protoWrite("\x1e" + JSON.stringify(obj).replace(/\\ud[89a-f][0-9a-f]{2}/g, "\\ufffd") + "\n");
const say = (id, level, message, fields, printed) => {
  const text = typeof message === "string" ? message : format(message);
  tell({ call: "log", id, level, message: text.slice(0, 65536), fields: fieldsOf(fields), printed });
};
const logFor = (id) => {
  const at = (level) => (message, fields) => say(id, level, message, fields);
  return { debug: at("debug"), info: at("info"), warn: at("warn"), error: at("error") };
};
const metricsFor = (id) => {
  const measure = (kind) => (name, value, labels) =>
    tell({ call: "metric", id, kind, name: String(name), value: Number(value ?? (kind === "count" ? 1 : NaN)), labels: fieldsOf(labels) });
  return { count: measure("count"), gauge: measure("gauge"), time: measure("time") };
};

const stderrWrite = process.stderr.write.bind(process.stderr);
// Text written with no line end waits for the rest of its line, or for the end of its request.
const flushPrint = (request) => {
  const text = request.printed;
  request.printed = "";
  if (text) say(request.id, "info", text, undefined, true);
};
const print = (chunk, encoding, done) => {
  const request = saying.getStore();
  if (!request) return stderrWrite(chunk, encoding, done);
  request.printed += typeof chunk === "string" ? chunk : Buffer.from(chunk).toString();
  if (request.printed.endsWith("\n") || request.printed.length > 65536) {
    request.printed = request.printed.replace(/\n$/, "");
    flushPrint(request);
  }
  (typeof encoding === "function" ? encoding : done)?.();
  return true;
};
process.stdout.write = print;
process.stderr.write = print;
const printAt = (level) => (...args) => {
  const request = saying.getStore();
  if (request) say(request.id, level, format(...args), undefined, true);
  else stderrWrite(format(...args) + "\n");
};
console.log = printAt("info");
console.info = console.log;
console.debug = printAt("debug");
console.warn = printAt("warn");
console.error = printAt("error");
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

// ctx.signal (BLOK-463): aborts once the run was asked to stop, or nobody waits for the answer.
// Made when a handler first reads it.
const running = new Map();
const stop = (request) => {
  request.stopped = true;
  const reason = new Error("The run was asked to stop.");
  request.controller?.abort(Object.assign(reason, { name: "AbortError", code: "run_cancelled" }));
};
const signalOf = (request) => {
  if (!request.controller) {
    request.controller = new AbortController();
    if (request.stopped) stop(request);
  }
  return request.controller.signal;
};

async function handle(req, request) {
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
    const output = await fn(req.input, {
      ...req.ctx,
      sql,
      kv,
      deliver,
      write: req.ctx.write ? write : undefined,
      log: logFor(req.id),
      metrics: metricsFor(req.id),
      get signal() {
        return signalOf(request);
      },
    });
    await settled();
    flushPrint(request);
    frame({ id: req.id, ok: true, output: output ?? {} });
  } catch (err) {
    await settled();
    flushPrint(request);
    const code = typeof err?.code === "string" && err.code ? err.code : "node_runtime_error";
    const message = err instanceof Error ? err.message : String(err);
    // A 429's Retry-After, set by the handler on the error it throws: the run waits that long.
    const wait = Number(err?.retryAfterMs);
    frame({ id: req.id, ok: false, code, message, retryAfterMs: wait > 0 ? wait : undefined, details: detailsOf(err) });
  } finally {
    running.delete(req.id);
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
  if (msg.stop) {
    const request = running.get(msg.id);
    if (request) stop(request);
    continue;
  }
  if (msg.module === undefined) {
    const resolve = replies.get(msg.id);
    replies.delete(msg.id);
    resolve?.(msg);
    continue;
  }
  const request = { id: msg.id, printed: "", stopped: false, controller: undefined };
  running.set(msg.id, request);
  saying.run(request, handle, msg, request);
}
"#;

pub(super) const PYTHON_WORKER_SCRIPT: &str = r#"
import builtins, contextvars, importlib.machinery, importlib.util, json, os, sys, threading, types

proto_out = sys.stdout
cache = {}
# A thread the handler started may log while the handler's own answers go out.
proto_lock = threading.RLock()

def frame(obj):
    text = "\x1e" + json.dumps(obj) + "\n"
    with proto_lock:
        proto_out.write(text)
        proto_out.flush()

# What a handler says (ADR 0072): ctx["log"], ctx["metrics"] and what it prints leave as frames no
# reply answers, with the id of the request that said it, so the host knows the run of each line.
saying = contextvars.ContextVar("blok_request", default=None)

def fields_of(fields):
    if fields is None:
        return None
    if not isinstance(fields, dict):
        fields = {"error" if isinstance(fields, BaseException) else "value": fields}
    try:
        return json.loads(json.dumps(fields, default=str, allow_nan=False))
    except Exception:
        return {"fields": repr(fields)}

def say(request, level, message, fields=None, printed=False):
    line = {"call": "log", "id": request, "level": level, "message": str(message)[:65536].encode("utf-8", "replace").decode()}
    fields = fields_of(fields)
    if fields:
        line["fields"] = fields
    if printed:
        line["printed"] = True
    frame(line)

# ctx["log"].info("charged", {"cents": 990}) or ctx["log"].info("charged", cents=990)
class Log:
    def __init__(self, request):
        self._request = request
    def debug(self, message, fields=None, **more):
        say(self._request, "debug", message, joined(fields, more))
    def info(self, message, fields=None, **more):
        say(self._request, "info", message, joined(fields, more))
    def warn(self, message, fields=None, **more):
        say(self._request, "warn", message, joined(fields, more))
    def error(self, message, fields=None, **more):
        say(self._request, "error", message, joined(fields, more))
    warning = warn

def joined(fields, more):
    return {**(fields if isinstance(fields, dict) else {} if fields is None else {"value": fields}), **more} if more else fields

class Metrics:
    def __init__(self, request):
        self._request = request
    def _give(self, kind, name, value, labels):
        try:
            value = float(value)
        except Exception:
            value = None
        if value is not None and value - value != 0:
            value = None
        frame({"call": "metric", "id": self._request, "kind": kind, "name": str(name), "value": value, "labels": fields_of(labels)})
    def count(self, name, value=1, labels=None):
        self._give("count", name, value, labels)
    def gauge(self, name, value, labels=None):
        self._give("gauge", name, value, labels)
    def time(self, name, value, labels=None):
        self._give("time", name, value, labels)

# sys.stdout and sys.stderr of the handlers: a line printed while a request runs is one of its lines.
class Printed:
    def __init__(self, stream):
        self._stream = stream
        self._text = ""
    def write(self, text):
        if saying.get() is None:
            return self._stream.write(text)
        with proto_lock:
            self._text += text
            if self._text.endswith("\n") or len(self._text) > 65536:
                self.end()
        return len(text)
    def end(self):
        text, self._text = self._text, ""
        text = text[:-1] if text.endswith("\n") else text
        if text:
            say(saying.get(), "info", text, printed=True)
    def writelines(self, lines):
        for line in lines:
            self.write(line)
    def __getattr__(self, name):
        return getattr(self._stream, name)

printed_out, printed_err = Printed(sys.stderr), Printed(sys.stderr)
sys.stdout, sys.stderr = printed_out, printed_err

def end_prints():
    printed_out.end()
    printed_err.end()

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

# The files beside a handler (BLOK-656): `from helper import rate` and `from .helper import rate` read
# the node's own helper.py, as a module of that node alone, and `from ....lib.base.base import rate`
# follows the folders up to a shared one. Python's library and the handlers of the folder keep their
# names: a stripe.py that imports stripe gets the package.
def beside(folder, name):
    if name in getattr(sys, "stdlib_module_names", ()) or os.path.isfile(os.path.join(folder, name + ".contract.json")):
        return False
    path = os.path.join(folder, name)
    return (path + ".py" not in cache and os.path.isfile(path + ".py")) or os.path.isfile(os.path.join(path, "__init__.py"))

# A folder as a package of its own; its name, by path.
places = {}

def place(folder):
    if folder not in places:
        package = types.ModuleType(f"_blok_folder_{len(places)}")
        package.__path__, package.__package__ = [folder], package.__name__
        sys.modules[package.__name__] = package
        node_builtins[package.__name__] = importer(package.__name__, folder)
        places[folder] = package.__name__
    return places[folder]

def importer(root, root_folder):
    def imports(name, globals=None, locals=None, fromlist=(), level=0):
        package, file = (globals or {}).get("__package__"), (globals or {}).get("__file__")
        if not package or not file or 0 < level <= package.count(".") + 1:
            return builtins.__import__(name, globals, locals, fromlist, level)
        folder = os.path.dirname(file)
        if level:
            above = place(os.path.normpath(os.path.join(folder, *[".."] * (level - 1))))
            return builtins.__import__(f"{above}.{name}" if name else above, globals, locals, fromlist, 0)
        first = name.partition(".")[0]
        for package, folder in ((package, folder), (root, root_folder)):
            if beside(folder, first):
                found = builtins.__import__(f"{package}.{name}", globals, locals, fromlist, 0)
                return found if fromlist else sys.modules[f"{package}.{first}"]
        return builtins.__import__(name, globals, locals, fromlist, 0)
    return {**vars(builtins), "__import__": imports}

class NodeLoader(importlib.machinery.SourceFileLoader):
    # No __pycache__: it knows a file by its size and the second it was saved in, so an edit that
    # comes right after another one would run the code before it.
    def path_stats(self, path):
        raise OSError("not cached")
    def exec_module(self, module):
        module.__dict__["__builtins__"] = node_builtins[module.__name__.partition(".")[0]]
        super().exec_module(module)

class NodeFinder:
    @staticmethod
    def find_spec(name, path=None, target=None):
        if name.partition(".")[0] not in node_builtins:
            return None
        spec = importlib.machinery.PathFinder.find_spec(name, path, target)
        if spec is not None and type(spec.loader) is importlib.machinery.SourceFileLoader:
            spec.loader = NodeLoader(name, spec.origin)
        return spec

node_builtins = {}
sys.meta_path.insert(0, NodeFinder)

def load_mod(path):
    mod = cache.get(path)
    if mod is None:
        node, folder = f"_blok_node_{len(node_builtins)}", os.path.dirname(path)
        node_builtins[node] = importer(node, folder)
        spec = importlib.util.spec_from_file_location(node, path, loader=NodeLoader(node, path), submodule_search_locations=[folder])
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load Python module at {path}")
        mod = importlib.util.module_from_spec(spec)
        # In sys.modules as any module is: a dataclass, pickle or typing looks its own up there.
        sys.modules[node] = cache[path] = mod
        try:
            spec.loader.exec_module(mod)
        except BaseException:
            del cache[path]
            raise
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

# ctx["stopped"]() (BLOK-463): whether the run was asked to stop, or nobody waits for the answer.
def stopped():
    try:
        return bool(call({"call": "stopped"}, "stopped").get("value"))
    except Exception:
        return True

while True:
    line = sys.stdin.readline()
    if not line:
        break
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        request = req.get("id")
        saying.set(request)
        mod = load_mod(req["module"])
        fn = getattr(mod, "execute", None) or getattr(mod, "run", None)
        if not callable(fn):
            frame({"ok": False, "code": "invalid_handler", "message": f"Module {req['module']} must define execute(input, ctx)."})
            continue
        out = fn(req["input"], {**req["ctx"], "sql": sql, "kv": kv, "stopped": stopped, "deliver": deliver, "write": write if req["ctx"].get("write") else None, "log": Log(request), "metrics": Metrics(request)})
        end_prints()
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
        end_prints()
        frame(failed)
    finally:
        end_prints()
        saying.set(None)
"#;
