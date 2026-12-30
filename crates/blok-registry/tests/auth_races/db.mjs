// Two real connections for the race driver, with the transaction of a step as the host makes it
// (ADR 0027): SQLite through node:sqlite, Postgres through the few messages of its protocol a test
// needs, so the test has nothing to install.
import { createHash, createHmac, pbkdf2Sync, randomBytes } from "node:crypto";
import { connect } from "node:net";
import { DatabaseSync } from "node:sqlite";

const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const isBusy = (err) => /database is locked/.test(err?.message ?? "");

class Sqlite {
  constructor(file) {
    this.db = new DatabaseSync(file);
    this.db.exec("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 0");
    this.waiting = false;
  }
  // A busy database is asked again, as `busy_timeout` does, without stopping the other connection.
  async query(text, params = []) {
    for (;;) {
      try {
        const stmt = this.db.prepare(text.replace(/\$(\d+)/g, "?$1"));
        const reads = /^\s*select/i.test(text);
        const out = reads ? { rows: stmt.all(...params) } : { rows: [], rowsAffected: Number(stmt.run(...params).changes) };
        this.waiting = false;
        return { rowsAffected: out.rows.length, ...out };
      } catch (err) {
        if (!isBusy(err)) throw err;
        this.waiting = true;
        await sleep(2);
      }
    }
  }
  async script(text) {
    this.db.exec(text);
  }
  async blocked() {
    return this.waiting;
  }
  begin() {
    return this.query("BEGIN IMMEDIATE");
  }
  close() {
    this.db.close();
  }
}

const cstr = (text) => Buffer.from(`${text}\0`);
const int32 = (n) => { const b = Buffer.alloc(4); b.writeInt32BE(n); return b; };
const int16 = (n) => { const b = Buffer.alloc(2); b.writeInt16BE(n); return b; };
const message = (type, ...parts) => {
  const body = Buffer.concat(parts);
  return Buffer.concat([Buffer.from(type), int32(body.length + 4), body]);
};
const NUMBERS = new Set([20, 21, 23]);

class Postgres {
  static async open(url, watcher) {
    const at = new URL(url);
    const pg = new Postgres();
    pg.watcher = watcher;
    pg.left = Buffer.alloc(0);
    pg.waits = [];
    pg.inbox = [];
    pg.socket = connect(Number(at.port || 5432), at.hostname);
    pg.socket.on("data", (chunk) => pg.take(chunk));
    pg.socket.on("error", (err) => pg.waits.splice(0).forEach((w) => w.reject(err)));
    const user = decodeURIComponent(at.username || "postgres");
    const start = Buffer.concat([int32(196608), cstr("user"), cstr(user), cstr("database"), cstr(at.pathname.slice(1)), Buffer.from([0])]);
    pg.socket.write(Buffer.concat([int32(start.length + 4), start]));
    await pg.signIn(user, decodeURIComponent(at.password));
    pg.pid = Number((await pg.query("SELECT pg_backend_pid() AS pid")).rows[0].pid);
    return pg;
  }
  take(chunk) {
    this.left = Buffer.concat([this.left, chunk]);
    while (this.left.length >= 5) {
      const size = this.left.readInt32BE(1) + 1;
      if (this.left.length < size) return;
      const got = { type: String.fromCharCode(this.left[0]), body: this.left.subarray(5, size) };
      this.left = this.left.subarray(size);
      const wait = this.waits.shift();
      if (wait) wait.resolve(got);
      else this.inbox.push(got);
    }
  }
  next() {
    const got = this.inbox.shift();
    return got ? Promise.resolve(got) : new Promise((resolve, reject) => this.waits.push({ resolve, reject }));
  }
  async signIn(user, password) {
    const nonce = randomBytes(18).toString("base64");
    const first = `n=,r=${nonce}`;
    let auth = "";
    for (;;) {
      const { type, body } = await this.next();
      if (type === "E") throw this.error(body);
      if (type === "Z") return;
      if (type !== "R") continue;
      const step = body.readInt32BE(0);
      if (step === 3) this.socket.write(message("p", cstr(password)));
      if (step === 5) {
        const md5 = (...parts) => createHash("md5").update(Buffer.concat(parts.map((p) => Buffer.from(p)))).digest("hex");
        this.socket.write(message("p", cstr(`md5${md5(md5(password, user), body.subarray(4, 8))}`)));
      }
      if (step === 10) this.socket.write(message("p", cstr("SCRAM-SHA-256"), int32(first.length + 3), Buffer.from(`n,,${first}`)));
      if (step === 11) {
        const server = body.subarray(4).toString();
        const [, r, s, i] = /^r=([^,]+),s=([^,]+),i=(\d+)/.exec(server);
        const salted = pbkdf2Sync(password, Buffer.from(s, "base64"), Number(i), 32, "sha256");
        const mac = (key, text) => createHmac("sha256", key).update(text).digest();
        const client = mac(salted, "Client Key");
        auth = `c=biws,r=${r}`;
        const signed = mac(createHash("sha256").update(client).digest(), `${first},${server},${auth}`);
        const proof = Buffer.from(client.map((byte, n) => byte ^ signed[n])).toString("base64");
        this.socket.write(message("p", Buffer.from(`${auth},p=${proof}`)));
      }
    }
  }
  error(body) {
    const fields = Object.fromEntries(body.toString().split("\0").filter(Boolean).map((f) => [f[0], f.slice(1)]));
    return Object.assign(new Error(`${fields.C}: ${fields.M}`), { code: fields.C });
  }
  async answer() {
    let failed = null;
    let columns = [];
    const out = { rows: [], rowsAffected: 0 };
    for (;;) {
      const { type, body } = await this.next();
      if (type === "E") failed = this.error(body);
      if (type === "T") columns = this.columns(body);
      if (type === "D") out.rows.push(this.row(body, columns));
      if (type === "C") out.rowsAffected = Number(/(\d+)\0$/.exec(body.toString())?.[1] ?? 0);
      if (type !== "Z") continue;
      if (failed) throw failed;
      return out;
    }
  }
  columns(body) {
    const found = [];
    for (let at = 2; at < body.length;) {
      const end = body.indexOf(0, at);
      found.push({ name: body.toString("utf8", at, end), type: body.readInt32BE(end + 7) });
      at = end + 19;
    }
    return found;
  }
  row(body, columns) {
    const row = {};
    let at = 2;
    for (const { name, type } of columns) {
      const size = body.readInt32BE(at);
      at += 4;
      const text = size < 0 ? null : body.toString("utf8", at, at + size);
      row[name] = text !== null && NUMBERS.has(type) ? Number(text) : text;
      at += Math.max(size, 0);
    }
    return row;
  }
  query(text, params = []) {
    const values = params.flatMap((p) => {
      if (p === null || p === undefined) return [int32(-1)];
      const value = Buffer.from(String(p));
      return [int32(value.length), value];
    });
    this.socket.write(Buffer.concat([
      message("P", cstr(""), cstr(text), int16(0)),
      message("B", cstr(""), cstr(""), int16(0), int16(params.length), ...values, int16(0)),
      message("D", Buffer.from("P"), cstr("")),
      message("E", cstr(""), int32(0)),
      message("S"),
    ]));
    return this.answer();
  }
  script(text) {
    this.socket.write(message("Q", cstr(text)));
    return this.answer();
  }
  async blocked() {
    const { rows } = await this.watcher.query("SELECT 1 AS yes FROM pg_stat_activity WHERE pid = $1::int AND wait_event_type = 'Lock'", [this.pid]);
    return rows.length > 0;
  }
  begin() {
    return this.query("BEGIN");
  }
  close() {
    this.socket.end();
  }
}

/** Two connections of one database, each migrated from `migrations` once, and `reset` between cases. */
export async function open(kind, { file, url, migrations }) {
  let connections;
  let done = async () => {};
  if (kind === "sqlite") {
    connections = [new Sqlite(file), new Sqlite(file)];
  } else {
    const admin = await Postgres.open(url);
    const name = `blok_auth_races_${process.pid}`;
    await admin.script(`CREATE DATABASE ${name}`);
    const own = new URL(url);
    own.pathname = `/${name}`;
    const watcher = await Postgres.open(own.href);
    connections = [await Postgres.open(own.href, watcher), await Postgres.open(own.href, watcher)];
    done = async () => {
      for (const c of [...connections, watcher]) c.close();
      await admin.script(`DROP DATABASE ${name} WITH (FORCE)`);
      admin.close();
    };
  }
  for (const text of migrations) await connections[0].script(text);
  return { connections, done };
}

async function runList(conn, list) {
  const out = [];
  for (const { sql, params, expect } of list) {
    const answer = await conn.query(sql, params);
    if (expect && answer.rowsAffected !== expect.rows) {
      throw Object.assign(new Error(`expected ${expect.rows} rows, got ${answer.rowsAffected}`), { code: "sql_expect_failed" });
    }
    out.push(answer);
  }
  return out;
}

/**
 * Runs `node` as one step on `conn`: one transaction from its first list to its end, each list in a
 * savepoint, kept when it ends with an error of `keeps`. With `loose` each list commits by itself.
 * `pause(n)` is awaited before the n-th list, and once more before the commit.
 */
export async function step(conn, node, input, { connections = {}, keeps = [], loose = false, pause = async () => {}, now } = {}) {
  let open = false;
  let lists = 0;
  const sql = async (text, params) => {
    await pause(lists++);
    if (!open) {
      await conn.begin();
      open = true;
    }
    const list = Array.isArray(text) ? text : [{ sql: text, params }];
    await conn.query("SAVEPOINT list");
    let out;
    try {
      out = await runList(conn, list);
    } catch (err) {
      await conn.query("ROLLBACK TO SAVEPOINT list");
      if (loose) await end("COMMIT");
      throw err;
    }
    await conn.query("RELEASE SAVEPOINT list");
    if (loose) await end("COMMIT");
    return Array.isArray(text) ? out : out[0];
  };
  const end = async (how) => {
    if (open) await conn.query(how);
    open = false;
  };
  try {
    const output = await node(input, { connections, sql, now });
    await pause(lists++);
    await end("COMMIT");
    return { output, lists };
  } catch (err) {
    await end(keeps.includes(err.code) ? "COMMIT" : "ROLLBACK");
    if (typeof err.code !== "string" || /^[0-9A-Z]{5}$/.test(err.code)) throw err;
    return { error: err.code, lists };
  }
}

/** Starts `work` on `conn` and answers once it ended or waits for a lock of the other connection. */
export async function startAndSettle(conn, work) {
  const run = { ended: false };
  run.promise = work().finally(() => { run.ended = true; });
  run.promise.catch(() => {});
  while (!run.ended && !(await conn.blocked())) await sleep(1);
  return run;
}
