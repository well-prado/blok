// The node side of kv_bench.rs: times each `await ctx.kv.*` call, and, with `input.redis`
// ("host:port"), the same operations against Redis over a plain RESP socket from this handler.
import net from "node:net";

const KEYS = 1000;

function stats(times) {
  times.sort((a, b) => a - b);
  const at = (perMille) => Math.round(times[Math.floor(((times.length - 1) * perMille) / 1000)] * 1000);
  return { p50_us: at(500), p99_us: at(990), max_us: at(1000) }; // microseconds
}

async function timed(ops, call) {
  const times = new Array(ops);
  for (let i = 0; i < ops; i++) {
    const started = process.hrtime.bigint();
    await call(i);
    times[i] = Number(process.hrtime.bigint() - started) / 1e6;
  }
  return stats(times);
}

async function bench(ops, kv) {
  const value = (i) => ({ n: i, name: "a value of some size" });
  for (let i = 0; i < 500; i++) await kv.set(`warm:${i % 10}`, value(i)); // warm up
  const set = await timed(ops, (i) => kv.set(`bench:${i % KEYS}`, value(i)));
  for (let i = 0; i < KEYS; i++) await kv.get(`bench:${i}`); // fills the cache after the writes
  return {
    set,
    "get (cache)": await timed(ops, (i) => kv.get(`bench:${i % KEYS}`)),
    "get (table)": await timed(ops, (i) => kv.get(`bench:${i % KEYS}`, { fresh: true })),
    incr: await timed(ops, (i) => kv.incr(`bench:counter:${i % 100}`)),
  };
}

// A minimal Redis client: one command in flight, replies parsed as simple, bulk or integer.
async function redisClient(address) {
  const [host, port] = address.split(":");
  const socket = net.createConnection({ host, port: Number(port) });
  socket.setNoDelay(true);
  await new Promise((resolve, reject) => {
    socket.once("connect", resolve);
    socket.once("error", reject);
  });
  let buffer = Buffer.alloc(0);
  let waiting = null;
  const parse = () => {
    const end = buffer.indexOf("\r\n");
    if (end < 0) return undefined;
    const kind = String.fromCharCode(buffer[0]);
    const head = buffer.subarray(1, end).toString();
    if (kind === "$") {
      const size = Number(head);
      if (size < 0) return { value: null, used: end + 2 };
      if (buffer.length < end + 2 + size + 2) return undefined;
      return { value: buffer.subarray(end + 2, end + 2 + size).toString(), used: end + 4 + size };
    }
    if (kind === "-") throw new Error(head);
    return { value: kind === ":" ? Number(head) : head, used: end + 2 };
  };
  socket.on("data", (chunk) => {
    buffer = Buffer.concat([buffer, chunk]);
    const reply = parse();
    if (reply && waiting) {
      buffer = buffer.subarray(reply.used);
      const done = waiting;
      waiting = null;
      done(reply.value);
    }
  });
  const send = (...args) =>
    new Promise((resolve) => {
      waiting = resolve;
      let out = `*${args.length}\r\n`;
      for (const arg of args) out += `$${Buffer.byteLength(arg)}\r\n${arg}\r\n`;
      socket.write(out);
    });
  return {
    socket,
    set: (key, value) => send("SET", key, JSON.stringify(value)),
    get: async (key) => {
      const text = await send("GET", key);
      return text === null ? null : JSON.parse(text);
    },
    incr: (key) => send("INCR", key),
  };
}

export default async function execute(input, ctx) {
  const ops = input.ops ?? 10000;
  const out = { blok: await bench(ops, ctx.kv) };
  if (input.redis) {
    const redis = await redisClient(input.redis);
    // Redis has no cache in front of it: both gets are the same read.
    out.redis = await bench(ops, { ...redis, get: (key) => redis.get(key) });
    redis.socket.end();
  }
  return out;
}
