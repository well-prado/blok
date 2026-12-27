// Steps brought from n8n that look past the items they get: what earlier runs saw, two lists side
// by side, the names of fields, and what is inside a file.
// Written by `blokctl import n8n`; it is yours to change.
import { gunzipSync, inflateRawSync } from "node:zlib";
import { binary, file, get, items, oneByOne, scope, written } from "../lib/items.mjs";

const fail = (message) => Object.assign(new Error(message), { code: "expression_failed" });

// ---------------------------------------------------------------- what earlier runs saw

/** Items by the text of their value: numbers first, from the smallest, then the rest as they came. */
const byValue = (list) => {
  const groups = {};
  for (const { item, value } of list) (groups[value] ??= []).push(item);
  return Object.entries(groups);
};
/** Whose memory it is: of the step, or of every such step of the workflow. */
const placeOf = ({ workflow, name }, { shared }) => (shared ? workflow.id : `${workflow.id}/${name}`);
const highest = {
  number(value) {
    const number = Number(value);
    if (written(value).trim() === "" || Number.isNaN(number)) throw fail(`"${written(value)}" is not a number to compare with the ones before.`);
    return number;
  },
  date(value) {
    const at = value instanceof Date ? value.getTime() : Date.parse(written(value));
    if (Number.isNaN(at)) throw fail(`"${written(value)}" is not a date to compare with the ones before.`);
    return at;
  },
};

/** Keeps the values of this run that no other had; a step that starts again gets the same ones. */
async function claimed({ ctx }, place, values, size) {
  const run = ctx.stepKey ?? crypto.randomUUID();
  const now = ctx.now * 1000;
  for (let at = 0; at < values.length; at += 200) {
    const some = values.slice(at, at + 200);
    const rows = some.map((_, i) => `($1, $${i * 2 + 3}, $2, $${i * 2 + 4})`).join(", ");
    await ctx.sql(`INSERT INTO n8n_seen (place, item, run, at) VALUES ${rows} ON CONFLICT (place, item) DO NOTHING`, [place, run, ...some.flatMap((value, i) => [value, now + at + i])]);
  }
  const { rows } = await ctx.sql("SELECT item FROM n8n_seen WHERE place = $1 AND run = $2", [place, run]);
  await ctx.sql("DELETE FROM n8n_seen WHERE place = $1 AND at <= (SELECT at FROM n8n_seen WHERE place = $1 ORDER BY at DESC LIMIT 1 OFFSET $2)", [place, size]);
  return new Set(rows.map((r) => r.item));
}

/** The highest value before this run, which leaves its own in its place. */
async function passed({ ctx }, place, value) {
  const run = ctx.stepKey ?? crypto.randomUUID();
  await ctx.sql(
    `INSERT INTO n8n_highest (place, run, value, before) VALUES ($1, $2, $3, NULL) ON CONFLICT (place) DO UPDATE SET
      before = CASE WHEN n8n_highest.run = excluded.run THEN n8n_highest.before ELSE n8n_highest.value END,
      value = CASE WHEN n8n_highest.value > excluded.value THEN n8n_highest.value ELSE excluded.value END,
      run = excluded.run`,
    [place, run, value],
  );
  const { rows } = await ctx.sql("SELECT before FROM n8n_highest WHERE place = $1", [place]);
  return rows[0].before ?? -Infinity;
}

/** Remove Duplicates that remembers: the items with a value no earlier run had, and the others. */
export const unseen = (options, how, make) =>
  items(options, async (run) => {
    const { by, size = 10000 } = how;
    const place = placeOf(options, how);
    const list = run.list.map((item, at) => ({ item, value: make(scope(run, at)) }));
    if (by) {
      const all = list.map(({ item, value }) => ({ item, value: written(value), at: highest[by](value) }));
      const before = await passed(run, place, Math.max(...all.map((one) => one.at)));
      const some = (test) => byValue(all.filter(test)).flatMap(([, group]) => group);
      return { items: some((one) => one.at > before), seen: some((one) => one.at <= before) };
    }
    const groups = byValue(list.map(({ item, value }) => ({ item, value: written(value) })));
    if (groups.length > size) throw fail(`${groups.length} different values are more than the ${size} the step remembers: raise "size".`);
    const mine = await claimed(run, place, groups.map(([value]) => value), size);
    const some = (are) => groups.filter(([value]) => mine.has(value) === are).flatMap(([, group]) => group);
    return { items: some(true), seen: some(false) };
  });

/** Forgets what the runs before saw. */
export const forgotten = (options, how) =>
  items(options, async (run) => {
    const place = placeOf(options, how);
    for (const table of ["n8n_seen", "n8n_highest"]) await run.ctx.sql(`DELETE FROM ${table} WHERE place = $1`, [place]);
    return run.list;
  });

// ---------------------------------------------------------------- two lists side by side

const nothing = (v) => v === undefined || v === null || v === "";
/** Whether two values are the same; `loose` takes "3" for 3, and nothing for an empty text. */
const same = (a, b, loose) => {
  if (loose && (nothing(a) || nothing(b))) return nothing(a) && nothing(b);
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object") return a === b || (loose && String(a) === String(b));
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const [names, others] = [Object.keys(a), Object.keys(b)];
  return names.length === others.length && names.every((name) => name in b && same(a[name], b[name], loose));
};

/** Compare Datasets: only in the first list, the same in both, different, only in the second. */
export const compared = (options, how) =>
  items(options, (run) => {
    const [first, second] = [run.inputs[0], run.inputs[1] ?? []];
    const read = (item, name) => (how.dots === false ? item.json[name] : get(item.json, name));
    const pairs = (a) => second.filter((b) => how.fields.every(([x, y]) => read(a, x) !== undefined && same(read(a, x), read(b, y), how.loose)));
    const [nameA, nameB] = how.names ?? ["inputA", "inputB"];
    const out = { onlyFirst: [], same: [], different: [], onlySecond: [] };
    const met = new Set();
    for (const a of first) {
      const found = pairs(a);
      if (!found.length) out.onlyFirst.push(a);
      for (const b of how.every ? found : found.slice(0, 1)) {
        met.add(b);
        const names = [...new Set([...Object.keys(a.json), ...Object.keys(b.json)])];
        const alike = names.filter((name) => same(a.json[name], b.json[name], how.loose));
        const apart = names.filter((name) => !alike.includes(name) && !(how.skip ?? []).includes(name));
        if (!apart.length) out.same.push(a);
        else out.different.push(shown(how, a, b, { alike, apart, nameA, nameB }));
      }
    }
    out.onlySecond = second.filter((b) => !met.has(b));
    return out;
  });

const shown = (how, a, b, { alike, apart, nameA, nameB }) => {
  if (how.take === "both") {
    const different = Object.fromEntries(apart.map((name) => [name, { [nameA]: a.json[name] ?? null, [nameB]: b.json[name] ?? null }]));
    const keys = Object.fromEntries(how.fields.map(([x]) => [x, get(a.json, x)]));
    return { json: { keys, same: Object.fromEntries(alike.map((name) => [name, a.json[name]])), different }, from: a.from };
  }
  const [taken, other] = how.take === "second" ? [b, a] : [a, b];
  const but = Object.fromEntries((how.except ?? []).map((name) => [name, other.json[name] ?? null]));
  return { json: { ...taken.json, ...but }, from: a.from };
};

// ---------------------------------------------------------------- names of fields

const isObject = (v) => v !== null && typeof v === "object" && !Array.isArray(v);
const renamed = (value, { search, by, deep = -1 }, level = 0) => {
  if (Array.isArray(value)) return value.map((one) => renamed(one, { search, by, deep }, level));
  if (!isObject(value) || (deep >= 0 && level > deep)) return value;
  return Object.fromEntries(Object.entries(value).map(([name, one]) => [name.replace(search, by), renamed(one, { search, by, deep }, level + 1)]));
};
const moved = (json, from, to) => {
  const value = get(json, from);
  if (value === undefined || from === to || !to) return json;
  const put = (o, [name, ...rest], v) => (rest.length ? { ...o, [name]: put(isObject(o?.[name]) ? o[name] : {}, rest, v) } : { ...o, [name]: v });
  const drop = (o, [name, ...rest]) => {
    if (!isObject(o)) return o;
    if (rest.length) return { ...o, [name]: drop(o[name], rest) };
    const { [name]: _, ...left } = o;
    return left;
  };
  const path = (name) => (name in json ? [name] : name.split("."));
  return put(drop(json, path(from)), to.split("."), value);
};

/** Rename Keys: one name for another, then each pattern, at any depth. */
export const renaming = (options, make) =>
  items(options, (run) => run.list.map((item, at) => {
    const { keys, patterns = [] } = make(scope(run, at));
    const json = keys.reduce((made, [from, to]) => moved(made, from, to), item.json);
    return { ...item, json: patterns.reduce((made, p) => renamed(made, { ...p, search: new RegExp(p.search, p.anyCase ? "i" : "") }), json) };
  }));

// ---------------------------------------------------------------- inside a file

const TYPES = {
  txt: "text/plain", csv: "text/csv", html: "text/html", htm: "text/html", json: "application/json", xml: "application/xml", pdf: "application/pdf", md: "text/markdown",
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp", svg: "image/svg+xml", mp3: "audio/mpeg", wav: "audio/wav", mp4: "video/mp4",
  zip: "application/zip", xls: "application/vnd.ms-excel", xlsx: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", docx: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
};
const typeOf = (name) => TYPES[name.split(".").at(-1).toLowerCase()] ?? "application/octet-stream";
/** What an archive may open to: a small one can hold a very big file. */
const MOST = 100 * 1024 * 1024;

/** The files of a zip, by its list at the end. */
function* unzip(bytes) {
  let end = bytes.length - 22;
  while (end >= 0 && bytes.readUInt32LE(end) !== 0x06054b50) end -= 1;
  if (end < 0) throw fail("The file is not a zip.");
  let at = bytes.readUInt32LE(end + 16);
  let left = MOST;
  for (let n = bytes.readUInt16LE(end + 10); n > 0; n -= 1) {
    if (bytes.readUInt32LE(at) !== 0x02014b50) throw fail("The zip is broken.");
    const [how, packed, size] = [bytes.readUInt16LE(at + 10), bytes.readUInt32LE(at + 20), bytes.readUInt32LE(at + 24)];
    const [name, extra, note] = [28, 30, 32].map((o) => bytes.readUInt16LE(at + o));
    const start = bytes.readUInt32LE(at + 42);
    const path = bytes.subarray(at + 46, at + 46 + name).toString();
    at += 46 + name + extra + note;
    if (path.endsWith("/")) continue;
    left -= size;
    if (left < 0) throw fail("The zip opens to more than 100 MB.");
    const from = start + 30 + bytes.readUInt16LE(start + 26) + bytes.readUInt16LE(start + 28);
    const body = bytes.subarray(from, from + packed);
    if (how !== 0 && how !== 8) throw fail(`"${path}" is packed in a way this step does not read.`);
    yield [path.split("/").at(-1), how === 8 ? inflateRawSync(body, { maxOutputLength: size + 1 }) : body];
  }
}

/** Compression, opening: each file inside becomes a file of the item. */
export const unpacked = (options, make) =>
  items(options, (run) => oneByOne(run, async (at, item) => {
    const { names, prefix } = make(at);
    const out = {};
    const add = (name, bytes) => {
      out[`${prefix}${Object.keys(out).length}`] = binary(bytes.toString("base64"), typeOf(name), name);
    };
    for (const name of names) {
      const one = file(item.binary, name);
      const bytes = Buffer.from(one.data, "base64");
      if (bytes[0] === 0x1f && bytes[1] === 0x8b) add((one.fileName ?? "file").replace(/\.gz$/i, ""), gunzipSync(bytes, { maxOutputLength: MOST }));
      else for (const [path, body] of unzip(bytes)) add(path, body);
    }
    return [{ json: item.json, binary: out, from: item.from }];
  }));
