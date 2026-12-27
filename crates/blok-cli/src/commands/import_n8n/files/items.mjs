// What a workflow imported from n8n needs to go on working with lists of items: each step gets the
// items of the one before it and gives its own, `{ json, binary?, from }`. `from` says which item of
// each earlier step it came from, which is what `$('Step').item` follows.
// Written by `blokctl import n8n`; it is yours to change.
import { AsyncLocalStorage } from "node:async_hooks";
import { createHash, createHmac } from "node:crypto";
import { STATUS_CODES } from "node:http";

const fail = (code, message) => Object.assign(new Error(message), { code });
/** The same error under a code the step's contract declares. */
const known = (error, code) =>
  ["expression_failed", "not_translated", "code_failed", "stopped", "call_failed"].includes(error?.code) ? error : fail(code, error?.message ?? String(error));
/** Stops where a part of the original still has to be written; take `pending` out once it is. */
const ready = (options) => {
  if (options.pending) throw fail("not_translated", `"${options.name}" is not ready: ${options.pending}`);
};
const isObject = (v) => v !== null && typeof v === "object" && !Array.isArray(v);
const isEmpty = (v) =>
  v === undefined || v === null || v === "" || (Array.isArray(v) && v.length === 0) ||
  (isObject(v) && !isDate(v) && Object.keys(v).length === 0);

/** Set by dates.mjs, which only the steps that read a date import. */
export const dates = { DateTime: null };
/** What ../jmespath/jmespath.mjs gives to the steps that search with it. */
export const searches = { search: null };
/** The workflow's time zone, for a date whose text names none. */
export const zones = new AsyncLocalStorage();
const isDate = (v) => v instanceof Date || Boolean(dates.DateTime?.isDateTime(v));

// ---------------------------------------------------------------- items

/** One input's items: its value is the list of lists that arrive there. */
const flat = (lists) => (lists ?? []).flatMap((list) => list ?? []);

/** An item as an expression sees it; `from` stays out of what `JSON.stringify` and `...` copy. */
const open = (item) => {
  const json = item.order ? Object.fromEntries(item.order.map((k) => [k, item.json[k]])) : (item.json ?? {});
  const seen = { json, ...(item.binary ? { binary: item.binary } : {}) };
  return Object.defineProperty(seen, "from", { value: item.from ?? {}, enumerable: false });
};

/** Gives each item its place in the step `name`, so that a later step can find it again. */
const stamp = (name, list, output = 0) =>
  list.map((item, at) => ({
    json: plain(item.json ?? {}),
    ...(item.binary ? { binary: item.binary } : {}),
    ...inPlace(item.json ?? {}),
    from: { ...item.from, [name]: output ? [output, at] : at },
  }));

/** The fields' order, when it says something: a run keeps its data with the names sorted. */
const inPlace = (json) => {
  const keys = Object.keys(json);
  return keys.every((k, at) => at === 0 || keys[at - 1] <= k) ? {} : { order: keys };
};

/** Dates leave a step as the text JSON gives them. */
const plain = (value) => (value === undefined ? null : JSON.parse(JSON.stringify(value)));

/** The outputs of an earlier step, read by `$('Step')`. */
function step(name, outputs, run) {
  if (!outputs) {
    const never = () => {
      throw fail("expression_failed", `The step "${name}" did not run before "${run.options.name}".`);
    };
    return { isExecuted: false, all: never, first: never, last: never, itemMatching: never, get item() { return never(); }, params: {}, context: {} };
  }
  const lists = outputs.map((sources) => flat([sources].flat(1)).map(open));
  const matching = (at) => {
    const place = run.list[at]?.from?.[name];
    if (Array.isArray(place)) return lists[place[0]]?.[place[1]];
    if (place !== undefined) return lists[0]?.[place];
    const all = lists.flat();
    // An item made without saying where it came from: only a step with one item has no doubt.
    if (all.length === 1 || all.length > 0 && run.list.length === 1) return all[0];
    if (all.length === run.list.length) return all[at];
    throw fail("expression_failed", `Item ${at} does not say which item of "${name}" it came from; use .first() or .all().`);
  };
  return {
    isExecuted: lists.some((list) => list.length > 0),
    all: (output) => (output === undefined ? (lists.find((l) => l.length) ?? []) : (lists[output] ?? [])),
    first: (output) => (output === undefined ? lists.flat()[0] : lists[output]?.[0]),
    last: (output) => (output === undefined ? lists.flat().at(-1) : lists[output]?.at(-1)),
    itemMatching: matching,
    get item() { return matching(run.at); },
    params: {},
    context: {},
  };
}

/** The address that goes on with a run that waits. */
const resuming = (route, input) => {
  const app = input.env?.BLOK_PUBLIC_APP_URL;
  if (!input.address) throw fail("expression_failed", "This step has no address of the run to give.");
  if (!app) throw fail("expression_failed", "Set BLOK_PUBLIC_APP_URL to the app's address: the link that goes on with the run needs it.");
  return `${app.replace(/\/$/, "")}/${route}/${input.address}`;
};

/** The names an expression or a piece of code may read, for the item at `at`. */
export function scope(run, at) {
  const { options, input, ctx, list } = run;
  const here = { ...run, at };
  const named = (name) => step(name, input.nodes?.[name], here);
  const byName = new Proxy({}, {
    get: (_, name) => {
      const found = named(name);
      const item = () => found.item ?? {};
      return { ...found, get json() { return item().json; }, get binary() { return item().binary; } };
    },
  });
  const zone = options.zone;
  return {
    $json: list[at]?.json ?? {},
    $binary: list[at]?.binary ?? {},
    $data: list[at]?.json ?? {},
    $input: {
      item: list[at],
      all: () => list,
      first: () => list[0],
      last: () => list.at(-1),
      params: {},
      context: {},
    },
    $: named,
    $node: byName,
    $item: (which) => scope(run, Number(which)),
    $items: (name) => (name === undefined ? list : named(name).all()),
    items: list,
    item: list[at],
    arrived: run.inputs[0],
    $helpers: helpers(list),
    // An agent's tool: what the model filled, and what of here a tool of the agent reads.
    $fromAI: fromModel(input),
    $fromAi: fromModel(input),
    $fromai: fromModel(input),
    handed: (whole, steps) => ({
      ...(whole ? { items: [{ ...list[at], from: list[at]?.from ?? {} }] } : {}),
      ...(Object.keys(steps).length ? { nodes: Object.fromEntries(Object.entries(steps).map(([name, slug]) => [slug, input.nodes?.[name] ?? null])) } : {}),
    }),
    $jmespath: (value, query) => searches.search(value, query),
    $jmesPath: (value, query) => searches.search(value, query),
    $itemIndex: at,
    $position: at,
    $runIndex: input.run ?? 0,
    $workflow: { active: true, ...options.workflow },
    $execution: {
      id: String(ctx.stepKey ?? "").split(":")[0],
      mode: "production",
      get resumeUrl() { return resuming("webhook-waiting", input); },
      get resumeFormUrl() { return resuming("form-waiting", input); },
      customData: { set() {}, setAll() {}, get() {}, getAll: () => ({}) },
    },
    $prevNode: { name: options.input ?? "", outputIndex: 0, runIndex: 0 },
    $env: input.env ?? {},
    $vars: input.env ?? {},
    $if: (test, yes, no) => (test ? yes : no),
    $ifEmpty: (value, other) => (isEmpty(value) ? other : value),
    $max: (...n) => Math.max(...n),
    $min: (...n) => Math.min(...n),
    numberList: (from, to) => Array.from({ length: to - from + 1 }, (_, i) => from + i),
    // Of a request that follows the pages of the answer.
    $pageCount: run.paging?.count,
    $request: run.paging?.request,
    $response: run.paging?.response,
    $getWorkflowStaticData: (kind) => (run.state[kind] ??= {}),
    get $now() { return dates.DateTime.fromMillis(ctx.now ?? Date.now(), { zone }); },
    get $today() { return dates.DateTime.fromMillis(ctx.now ?? Date.now(), { zone }).startOf("day"); },
  };
}

const fromModel = (input) => (name, _about, _type, otherwise) => input.ai?.[String(name).replace(/[^\w-]/g, "_")] ?? otherwise;

const outputsOf = (options) => options.outputs ?? ["items"];
const nothing = (options) => Object.fromEntries(outputsOf(options).map((name) => [name, []]));

/**
 * A step's handler. `work` gets the run and gives the list of items, or a list for each output.
 * A step no item reaches does nothing, as in n8n.
 */
export function items(options, work) {
  return async (input, ctx) => {
    const inputs = (input.inputs ?? [input.items]).map((lists) => flat(lists).map(open));
    const list = options.once ? inputs[0].slice(0, 1) : inputs[0];
    const run = { options, input, ctx, inputs, list, at: 0, state: {}, failed: [] };
    if (!inputs.some((one) => one.length > 0)) return { ...nothing(options), ...options.idle };
    ready(options);
    const key = `n8n:static:${options.workflow?.id}`;
    if (options.keepsState) run.state = (await ctx.kv.get(key)) ?? {};
    const before = JSON.stringify(run.state);
    let made;
    try {
      made = await zones.run(options.zone, () => work(run));
    } catch (thrown) {
      const error = known(thrown, options.failure ?? "expression_failed");
      if (!options.onError) throw error;
      const failed = [refusal(options, list[0] ?? { json: {} }, error.message)];
      made = { [outputsOf(options).includes("error") ? "error" : "items"]: failed };
    }
    if (options.keepsState && JSON.stringify(run.state) !== before) await ctx.kv.set(key, run.state);
    if (Array.isArray(made)) made = { items: made };
    if (run.failed.length) {
      const place = outputsOf(options).includes("error") ? "error" : outputsOf(options)[0];
      made = { ...made, [place]: [...(made[place] ?? []), ...run.failed] };
    }
    if (options.always && outputsOf(options).every((name) => !made[name]?.length)) {
      made = { ...made, [outputsOf(options)[0]]: [{ json: {}, from: list[0]?.from }] };
    }
    const outputs = outputsOf(options).map((name, at) => [name, stamp(options.name, made[name] ?? [], at)]);
    return { ...made, ...Object.fromEntries(outputs), ...said(options, outputs) };
  };
}

/** What the model reads of a tool's items. */
const said = (options, outputs) => (options.says ? { said: spoken(options, outputs.flatMap(([, list]) => list.map((item) => item.json))) } : {});
/** A client of an MCP server reads one text. */
const spoken = (options, value) => (!options.text || typeof value === "string" ? value : JSON.stringify(value ?? null));

/** The item that says why another failed; an output of its own for errors gets its fields too. */
export const refusal = (options, item, error) => ({ json: { ...(options.asked || outputsOf(options).includes("error") ? item.json : {}), error }, from: item.from });

/** Each item on its own: one that fails, in a step that goes on, leaves the others alone. */
const eachItem = (run, make) => run.list.flatMap((item, at) => alone(run, item, () => make(scope(run, at), item, at)));
const alone = (run, item, work) => {
  const refused = (thrown) => {
    if (!run.options.onError) throw thrown;
    const one = refusal(run.options, item, known(thrown, run.options.failure ?? "expression_failed").message);
    if (outputsOf(run.options).length === 1) return [one];
    run.failed.push(one);
    return [];
  };
  try {
    const made = work();
    return typeof made?.then === "function" ? made.catch(refused) : made;
  } catch (thrown) {
    return refused(thrown);
  }
};

/** The same, one after the other, for what waits. */
export const oneByOne = async (run, make) => {
  const out = [];
  for (const [at, item] of run.list.entries()) out.push(...await alone(run, item, () => make(scope(run, at), item, at)));
  return out;
};

/** What arrives goes on. With `pending` it stops the run where the original did its work. */
export const pass = (options) => items(options, (run) => run.list);

// ---------------------------------------------------------------- expressions

/** The value of an expression; reading inside something that is not there gives undefined. */
export function read(expression) {
  try {
    return expression();
  } catch (error) {
    if (error instanceof TypeError) return undefined;
    throw error;
  }
}

/** The same, as part of a text: a list or an object reads as JavaScript writes it there. */
export function text(expression) {
  const value = typeof expression === "function" ? read(expression) : expression;
  return value === undefined || value === null ? "" : String(value);
}

/** A value as a text of its own: a list or an object as JSON. */
export function written(value) {
  if (value === undefined || value === null) return "";
  if (dates.DateTime?.isDateTime(value)) return value.toISO();
  return typeof value === "object" ? JSON.stringify(value) : String(value);
}

const words = (s) => s.replace(/[^\p{L}\p{N}\s_-]/gu, "").split(/[\s_-]+/).filter(Boolean);
const query = (o) => new URLSearchParams(Object.entries(o).map(([k, v]) => [k, String(v)])).toString();
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const unique = (list, keys = []) =>
  list.filter((v, at) => at === list.findIndex((o) => (keys.length ? keys.every((k) => same(o?.[k], v?.[k])) : same(o, v))));
const toNumber = (v) => {
  const n = Number(v);
  if (Number.isNaN(n)) throw fail("expression_failed", `"${v}" is not a number.`);
  return n;
};
const toDate = (v, format) => {
  const { DateTime } = dates;
  if (DateTime.isDateTime(v)) return v;
  if (typeof v === "number") return format === "s" ? DateTime.fromSeconds(v) : DateTime.fromMillis(v);
  if (v instanceof Date) return DateTime.fromJSDate(v);
  const reads = format
    ? [() => DateTime.fromFormat(v, format)]
    : ["fromISO", "fromSQL", "fromRFC2822", "fromHTTP"].map((from) => () => DateTime[from](v, { setZone: true }));
  const found = [...reads, () => DateTime.fromJSDate(new Date(v))].map((one) => one()).find((d) => d.isValid);
  if (!found) throw fail("expression_failed", `"${v}" is not a date.`);
  return found;
};
/** A whole address or e-mail; a text that only has one inside is neither. */
const parsedUrl = (s) => (/^https?:\/\/\S+$/i.test(s) && URL.canParse(s) ? new URL(s) : undefined);

const letters = { ß: "ss", ł: "l", Ł: "L", ø: "o", Ø: "O", æ: "ae", Æ: "AE", œ: "oe", Œ: "OE", đ: "d", Đ: "D" };
const small = new Set("a an and as at because but by en for if in neither nor of on only or over per so some than that the to up upon via vs when with without yet".split(" "));
/** English titles: small words stay small between others, and so do addresses. */
const titled = (s) => {
  const parts = s.split(/(\s+)/);
  const ends = [parts.findIndex((p) => p.trim()), parts.findLastIndex((p) => p.trim())];
  return parts.map((part, at) => {
    if (/[.:@]\S/.test(part) || (small.has(part) && !ends.includes(at))) return part;
    return part.replace(/(^|-)([^\p{L}]*)(\p{Ll})/gu, (_, a, b, c) => a + b + c.toUpperCase());
  }).join("");
};

const any = {
  isEmpty: (v) => isEmpty(v),
  isNotEmpty: (v) => !isEmpty(v),
  toJsonString: (v) => JSON.stringify(v),
};
const onText = {
  base64Encode: (s) => Buffer.from(s).toString("base64"),
  base64Decode: (s) => Buffer.from(s, "base64").toString(),
  extractDomain: (s) => parsedUrl(s)?.hostname ?? s.match(/^(?:[^\s@]+@)?((?:[a-z0-9-]+\.)+[a-z]{2,})$/i)?.[1],
  extractEmail: (s) => s.match(/[^\s@<>"',;:]+@[^\s@<>"',;:]+\.[a-z]{2,}/i)?.[0],
  extractUrl: (s) => s.match(/https?:\/\/[^\s"'<>)]+/)?.[0],
  extractUrlPath: (s) => parsedUrl(s)?.pathname,
  hash: (s, kind = "md5") => createHash(kind.toLowerCase()).update(s).digest("hex"),
  isDomain: (s) => /^(?:[a-z0-9-]+\.)+[a-z]{2,}$/i.test(s),
  isEmail: (s) => /^[^\s@]+@[^\s@]+\.[a-z]{2,}$/i.test(s),
  isNumeric: (s) => s.trim() !== "" && !Number.isNaN(Number(s)),
  isUrl: (s) => /^https?:\/\/\S+$/i.test(s),
  parseJson: (s) => JSON.parse(s),
  quote: (s, mark = '"') => `${mark}${s.replaceAll(mark, `\\${mark}`)}${mark}`,
  removeTags: (s) => s.replace(/<[^>]*>/g, ""),
  removeMarkdown: (s) =>
    s.replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1").replace(/^\s{0,3}(?:#{1,6}|>|[-*+])\s+/gm, "").replace(/(\*\*|__|~~|`+|\*|_)(.+?)\1/g, "$2"),
  replaceSpecialChars: (s) => s.normalize("NFD").replace(/[\u0300-\u036f]/g, "").replace(/[ßłŁøØæÆœŒđĐ]/g, (c) => letters[c]),
  toBoolean: (s) => !["false", "0", "no", "off", ""].includes(s.trim().toLowerCase()),
  toNumber,
  toInt: (s) => Number.parseInt(s, 10),
  toFloat: (s) => Number.parseFloat(s),
  toSentenceCase: (s) => s.toLowerCase().replace(/(^\s*|[.!?]\s*)(\p{L})/gu, (_, a, b) => a + b.toUpperCase()),
  toSnakeCase: (s) => words(s).join("_").toLowerCase(),
  toTitleCase: titled,
  toDateTime: (s, format) => toDate(s, format),
  toDate: (s) => new Date(s),
  urlEncode: (s, whole) => (whole ? encodeURI(s) : encodeURIComponent(s)),
  urlDecode: (s, whole) => (whole ? decodeURI(s) : decodeURIComponent(s)),
};
const onNumber = {
  abs: Math.abs,
  ceil: Math.ceil,
  floor: Math.floor,
  round: (n, places = 0) => Number(n.toFixed(places)),
  isEmpty: (n) => n === 0,
  isNotEmpty: (n) => n !== 0,
  format: (n, locale = "en-US", how) => n.toLocaleString(locale, how),
  isEven: (n) => n % 2 === 0,
  isOdd: (n) => Math.abs(n % 2) === 1,
  isInteger: Number.isInteger,
  toBoolean: (n) => n !== 0,
  toNumber: (n) => n,
  toInt: Math.round,
  toFloat: (n) => n,
  toDateTime: (n, format) => toDate(n, format),
};
const onList = {
  append: (l, ...more) => [...l, ...more],
  average: (l) => (l.length ? onList.sum(l) / l.length : 0),
  chunk: (l, size) => Array.from({ length: Math.ceil(l.length / size) }, (_, i) => l.slice(i * size, (i + 1) * size)),
  compact: (l) => l.filter((v) => !isEmpty(v)),
  difference: (l, other) => l.filter((v) => !other.some((o) => same(o, v))),
  first: (l) => l[0],
  intersection: (l, other) => unique(l.filter((v) => other.some((o) => same(o, v)))),
  last: (l) => l.at(-1),
  max: (l) => Math.max(...l.map(toNumber)),
  min: (l) => Math.min(...l.map(toNumber)),
  mergeIntoObject: (l) => Object.assign({}, ...l),
  merge: (l, other) => Object.assign({}, ...(other ?? l).map((o, at) => ({ ...o, ...l[at] }))),
  pluck: (l, ...keys) => l.map((o) => {
    const some = keys.map((k) => o?.[k]).filter((v) => v !== undefined);
    return some.length > 1 ? some : some[0];
  }),
  randomItem: (l) => l[Math.floor(Math.random() * l.length)],
  removeDuplicates: (l, ...keys) => unique(l, keys.flat()),
  unique: (l, ...keys) => unique(l, keys.flat()),
  renameKeys: (l, from, to) => l.map((o) => Object.fromEntries(Object.entries(o).map(([k, v]) => [k === from ? to : k, v]))),
  smartJoin: (l, key, value) => Object.fromEntries(l.map((o) => [o[key], o[value]])),
  sum: (l) => l.reduce((all, n) => all + toNumber(n), 0),
  union: (l, other) => unique([...l, ...other]),
};
const pick = (o, keys) => Object.fromEntries(keys.filter((k) => o && k in o).map((k) => [k, o[k]]));
const onObject = {
  compact: (o) => Object.fromEntries(Object.entries(o).filter(([, v]) => !isEmpty(v))),
  hasField: (o, name) => Object.hasOwn(o, name),
  keys: Object.keys,
  values: Object.values,
  merge: (o, other) => ({ ...other, ...o }),
  removeField: (o, name) => Object.fromEntries(Object.entries(o).filter(([k]) => k !== name)),
  removeFieldsContaining: (o, part) => Object.fromEntries(Object.entries(o).filter(([, v]) => !String(v).includes(part))),
  keepFieldsContaining: (o, part) => Object.fromEntries(Object.entries(o).filter(([, v]) => String(v).includes(part))),
  urlEncode: (o) => query(o),
};
const onDate = {
  format: (d, how = "yyyy-MM-dd") => d.toFormat(how),
  plus: (d, n, unit) => d.plus(typeof n === "number" ? { [unit ?? "milliseconds"]: n } : n),
  minus: (d, n, unit) => d.minus(typeof n === "number" ? { [unit ?? "milliseconds"]: n } : n),
  beginningOf: (d, unit = "week") => d.startOf(unit),
  endOfMonth: (d) => d.endOf("month"),
  isWeekend: (d) => d.weekday > 5,
  isInLast: (d, n = 0, unit = "minutes") => d <= dates.DateTime.now() && d >= dates.DateTime.now().minus({ [unit]: n }),
  toDate: (d) => d.toJSDate(),
  diffTo: (d, other, unit = "days") => difference(d, other, unit),
  diffToNow: (d, unit = "days") => difference(d, dates.DateTime.now(), unit),
  extract: (d, part = "week") => (part === "week" ? d.weekNumber : d.get(part)),
  isBetween: (d, a, b) => d > toDate(a) && d < toDate(b),
  toDateTime: (d) => d,
  isEmpty: () => false,
  isNotEmpty: () => true,
};
const difference = (a, b, unit) => {
  const other = dates.DateTime.isDateTime(b) ? b : toDate(b);
  const gap = a.diff(other, unit).toObject();
  return Array.isArray(unit) ? gap : gap[unit.endsWith("s") ? unit : `${unit}s`];
};

/** A method n8n adds to a value: `$json.name.toTitleCase()`. The value's own method wins. */
export function ext(value, name, ...args) {
  const date = dates.DateTime?.isDateTime(value);
  if (date && onDate[name]) return onDate[name](value, ...args);
  if (typeof value?.[name] === "function") return value[name](...args);
  const own = typeof value === "string" ? onText
    : typeof value === "number" ? onNumber
    : typeof value === "boolean" ? { isEmpty: (v) => !v, isNotEmpty: (v) => v, toNumber: Number, toInt: Number, toBoolean: (v) => v }
    : Array.isArray(value) ? onList
    : value instanceof Date ? { toDateTime: toDate }
    : isObject(value) ? onObject : {};
  const method = own[name] ?? any[name];
  if (!method) throw new TypeError(`${name} is not a method of ${value}`);
  return method(value, ...args);
}

// ---------------------------------------------------------------- the steps n8n has of its own

const get = (o, path) =>
  isObject(o) && path in o ? o[path] : String(path).replace(/\[(\w+)\]/g, ".$1").split(".").reduce((v, k) => v?.[k.replace(/^["']|["']$/g, "")], o);
const put = (o, path, value, dots = true) => {
  const keys = dots ? String(path).replace(/\[(\w+)\]/g, ".$1").split(".") : [path];
  let at = o;
  for (const [i, key] of keys.slice(0, -1).entries()) {
    if (at[key] === null || typeof at[key] !== "object") at[key] = /^\d+$/.test(keys[i + 1]) ? [] : {};
    at = at[key];
  }
  at[keys.at(-1)] = value;
  return o;
};
const names = (value) => (Array.isArray(value) ? value : String(value ?? "").split(",")).map((s) => String(s).trim()).filter(Boolean);

const parsed = (value, what) => {
  if (typeof value !== "string") return value;
  try {
    return JSON.parse(value);
  } catch {
    throw fail("expression_failed", `${what} is not JSON: ${value.slice(0, 200)}`);
  }
};

const orNull = (make) => (v) => (v === undefined || v === null ? null : make(v));
const typed = {
  string: orNull((v) => written(v)),
  number: orNull((v) => (v === "" ? null : toNumber(v))),
  boolean: orNull((v) => (typeof v === "string" ? ["true", "1"].includes(v.trim().toLowerCase()) : Boolean(v))),
  array: orNull((v) => (v === "" ? [] : parsed(v, "The list"))),
  object: orNull((v) => (v === "" ? {} : parsed(v, "The object"))),
};

/** Edit Fields (Set). `make` gives `[name, type, value]` for each field, or one whole object. */
export const set = (options, how, make) =>
  items(options, (run) =>
    eachItem(run, (s, item) => {
      const made = make(s);
      const kept = how.keep === "all" ? structuredClone(item.json)
        : how.keep === "selected" ? pick(item.json, names(how.fields))
        : how.keep === "except" ? Object.fromEntries(Object.entries(item.json).filter(([k]) => !names(how.fields).includes(k)))
        : {};
      const json = Array.isArray(made)
        ? made.reduce((o, [name, type, value]) => {
            const as = (typed[type] ?? ((v) => v))(value);
            return as === undefined ? o : put(o, name, as, how.dots !== false);
          }, kept)
        : { ...kept, ...parsed(made, "The object") };
      return { json, binary: item.binary, from: item.from };
    }));

const lower = (v, o) => (o.ignoreCase && typeof v === "string" ? v.toLowerCase() : v);
const pattern = (raw) => {
  const parts = String(raw).match(/^\/(.*)\/([a-z]*)$/s);
  return parts ? new RegExp(parts[1], parts[2].replace("g", "")) : new RegExp(raw);
};
const when = (v) => (dates.DateTime?.isDateTime(v) ? v.toMillis() : typeof v === "number" ? v : new Date(v).getTime());
const compare = {
  equals: (a, b) => a === b,
  contains: (a, b) => (Array.isArray(a) ? a.includes(b) : written(a).includes(written(b))),
  startsWith: (a, b) => written(a).startsWith(written(b)),
  endsWith: (a, b) => written(a).endsWith(written(b)),
  regex: (a, b) => pattern(b).test(written(a)),
  gt: (a, b) => a > b,
  gte: (a, b) => a >= b,
  lt: (a, b) => a < b,
  lte: (a, b) => a <= b,
};
const sizes = { lengthEquals: "equals", lengthGt: "gt", lengthGte: "gte", lengthLt: "lt", lengthLte: "lte" };
const moments = { after: "gt", afterOrEquals: "gte", before: "lt", beforeOrEquals: "lte" };

/** Whether one condition holds: `[left, type, operation, right]`. */
function holds([left, type, operation, right], options) {
  const negative = operation.match(/^not([A-Z].*)$/);
  if (operation === "exists") return left !== undefined && left !== null;
  if (operation === "notExists") return left === undefined || left === null;
  if (operation === "empty") return isEmpty(left);
  if (operation === "notEmpty") return !isEmpty(left);
  if (operation === "true") return typed.boolean(left) === true;
  if (operation === "false") return typed.boolean(left) === false;
  if (operation === "lengthNotEquals") return !holds([left, type, "lengthEquals", right], options);
  if (negative) return !holds([left, type, negative[1][0].toLowerCase() + negative[1].slice(1), right], options);
  if (sizes[operation]) return compare[sizes[operation]](left?.length ?? 0, Number(right));
  const test = compare[moments[operation] ?? operation];
  if (!test) throw fail("expression_failed", `The condition "${operation}" is not known.`);
  if (type === "dateTime") return test(when(left), when(right));
  if (type === "number") return left !== undefined && left !== null && left !== "" && test(Number(left), Number(right));
  if (type === "boolean") return test(typed.boolean(left), typed.boolean(right));
  if (type === "string") return test(lower(written(left), options), lower(written(right), options));
  if (operation === "equals") return same(left, right);
  return Array.isArray(left) && options.ignoreCase ? test(left.map((v) => lower(v, options)), lower(right, options)) : test(left, right);
}
const all = (rule, options) =>
  rule.any ? rule.tests.some((t) => holds(t, options)) : rule.tests.every((t) => holds(t, options));

/** IF and Filter: `make` gives `{ any, tests }`. */
export const branch = (options, how, make) =>
  items(options, (run) => {
    const out = { yes: [], no: [] };
    const two = options.outputs?.includes("yes");
    // A condition that fails, in a step that goes on, does not hold.
    const test = (s) => {
      try {
        return all(make(s), how);
      } catch (thrown) {
        if (!options.onError || !two || options.outputs.includes("error")) throw thrown;
        return false;
      }
    };
    const refused = eachItem(run, (s, item) => { out[test(s) ? "yes" : "no"].push(item); return []; });
    return two ? out : { items: [...out.yes, ...refused] };
  });

/** Switch: `make` gives one rule for each output, or the number of the output. */
export const route = (options, how, make) =>
  items(options, (run) => {
    const out = nothing(options);
    eachItem(run, (s, item) => {
      const made = make(s);
      let hits = Array.isArray(made)
        ? made.flatMap((rule, at) => (all(rule, how) ? [at] : []))
        : [Number(made)];
      if (Array.isArray(made) && !how.every) hits = hits.slice(0, 1);
      if (how.to) hits = hits.map((at) => how.to[at]);
      if (!hits.length && how.otherwise !== undefined) hits = [how.otherwise];
      for (const at of hits) out[`out${at}`]?.push(item);
      return [];
    });
    return out;
  });

/** `b` over `a`, what is inside them too, as n8n merges two items; `whole` replaces it instead. */
const over = (a, b, how) =>
  Object.entries(b ?? {}).reduce((o, [k, v]) => {
    if (how.keepFilled && isEmpty(v) && !isEmpty(o[k])) return o;
    const alike = (isObject(v) && isObject(o[k])) || (Array.isArray(v) && Array.isArray(o[k]));
    o[k] = alike && !how.whole ? over(o[k], v, how) : v;
    return o;
  }, Array.isArray(a) ? [...a] : { ...a });
const both = (a, b, how) => {
  const from = { ...a.from, ...b.from };
  const prefer = how.prefer ?? (how.keep === "enrichInput2" ? 0 : 1);
  const [first, second] = prefer === 0 ? [b, a] : [a, b];
  const binary = a.binary || b.binary ? { ...first.binary, ...second.binary } : undefined;
  if (how.suffix) {
    const renamed = (o, n) => Object.fromEntries(Object.entries(o).map(([k, v]) => [`${k}_${n}`, v]));
    return { json: { ...renamed(a.json, 1), ...renamed(b.json, 2) }, binary, from };
  }
  return { json: over(first.json, second.json, how), binary, from };
};

/** Merge. `how.by`: append, position, fields, every (each with each) or input (one of them). */
export const merge = (options, how) =>
  items(options, (run) => {
    const [a = [], b = []] = run.inputs;
    if (how.by === "append") return run.inputs.flat();
    if (how.by === "input") return how.empty ? [{ json: {} }] : (run.inputs[how.use ?? 0] ?? []);
    if (how.by === "position") {
      const lengths = run.inputs.map((l) => l.length);
      const size = how.unpaired ? Math.max(...lengths) : Math.min(...lengths);
      return Array.from({ length: size }, (_, i) => run.inputs.map((l) => l[i]).filter(Boolean).reduce((x, y) => both(x, y, how)));
    }
    if (how.by === "every") return a.flatMap((x) => b.map((y) => both(x, y, how)));
    return joined(a, b, how);
  });

function joined(a, b, how) {
  const loose = (v) => (how.loose ? written(v) : JSON.stringify(v));
  const fits = (x, y) => how.fields.every(([l, r]) => {
    const left = get(x.json, l);
    return left !== undefined && loose(left) === loose(get(y.json, r));
  });
  const used = new Set();
  const pairs = [];
  const alone = [];
  for (const x of a) {
    let hits = b.filter((y) => fits(x, y));
    if (how.first) hits = hits.slice(0, 1);
    for (const y of hits) { used.add(y); pairs.push({ x, y }); }
    if (!hits.length) { alone.push(x); pairs.push({ x }); }
  }
  const rest = b.filter((y) => !used.has(y));
  const matched = pairs.filter((p) => p.y);
  const merged = (p) => (p.y ? both(p.x, p.y, how) : p.x);
  switch (how.keep) {
    case "keepNonMatches": {
      const marked = (list, n) => list.map((i) => ({ ...i, json: { ...i.json, _source: `input${n}` } }));
      return how.output === 0 ? alone : how.output === 1 ? rest : [...marked(alone, 1), ...marked(rest, 2)];
    }
    case "keepEverything": return [...pairs.map(merged), ...rest];
    case "enrichInput1": return pairs.map(merged);
    case "enrichInput2": return b.flatMap((y) => {
      const hits = matched.filter((p) => p.y === y);
      return hits.length ? hits.map(merged) : [y];
    });
    default: return how.output === 0 ? a.filter((x) => !alone.includes(x)) : how.output === 1 ? b.filter((y) => used.has(y)) : matched.map(merged);
  }
}

/** Split Out: an item for each entry of a list. */
export const splitOut = (options, make) =>
  items(options, (run) =>
    eachItem(run, (s, item) => {
      const how = make(s);
      const fields = names(how.field);
      const targets = names(how.as);
      const lists = fields.map((f) => {
        const value = get(item.json, f);
        return Array.isArray(value) ? value : isObject(value) ? Object.values(value) : value === undefined || value === null ? [] : [value];
      });
      const rest = how.include === "allOtherFields" ? Object.fromEntries(Object.entries(item.json).filter(([k]) => !fields.includes(k)))
        : how.include === "selectedOtherFields" ? Object.fromEntries(names(how.others).map((f) => [f, get(item.json, f)])) : {};
      return Array.from({ length: Math.max(0, ...lists.map((l) => l.length)) }, (_, i) => {
        const whole = fields.length === 1 && !targets.length && isObject(lists[0][i]) && how.include !== "allOtherFields" && how.include !== "selectedOtherFields";
        const json = whole ? lists[0][i]
          : { ...rest, ...Object.fromEntries(fields.flatMap((f, n) => (lists[n][i] === undefined ? [] : [[targets[n] ?? f, lists[n][i]]]))) };
        return { json, from: item.from };
      });
    }));

/** Aggregate: one item out of all of them. */
export const aggregate = (options, make) =>
  items(options, (run) => {
    const how = make(scope(run, 0));
    const from = run.list[0]?.from;
    if (how.whole) {
      const some = names(how.fields);
      const kept = run.list.map((i) => (how.include === "specifiedFields" ? pick(i.json, some)
        : how.include === "allFieldsExcept" ? Object.fromEntries(Object.entries(i.json).filter(([k]) => !some.includes(k))) : i.json));
      return [{ json: { [how.as || "data"]: kept }, from }];
    }
    const json = {};
    for (const { field, as } of how.lists) {
      let values = run.list.map((i) => get(i.json, field));
      if (!how.keepMissing) values = values.filter((v) => v !== undefined && v !== null);
      if (how.flat) values = values.flat();
      put(json, as || String(field).split(".").at(-1), values);
    }
    return [{ json, from }];
  });

const inOrder = (a, b) => {
  const [x, y] = typeof a === "string" && typeof b === "string" ? [a.toLowerCase(), b.toLowerCase()] : [a, b];
  return x === y ? 0 : x < y ? -1 : 1;
};

/** Sort by `[field, descending]`. */
export const sort = (options, make) =>
  items(options, (run) => {
    const fields = make(scope(run, 0));
    return [...run.list].sort((a, b) => {
      for (const [field, down] of fields) {
        const order = inOrder(get(a.json, field), get(b.json, field));
        if (order) return down ? -order : order;
      }
      return 0;
    });
  });

/** Limit: the first or the last items. */
export const limit = (options, make) =>
  items(options, (run) => {
    const { max, last } = make(scope(run, 0));
    return last ? run.list.slice(-max) : run.list.slice(0, max);
  });

/** Remove Duplicates among the items that came together. */
export const distinct = (options, make) =>
  items(options, (run) => {
    const how = make(scope(run, 0));
    const some = names(how.fields);
    const part = (i) => JSON.stringify(how.compare === "selectedFields" ? some.map((f) => get(i.json, f))
      : how.compare === "allFieldsExcept" ? Object.entries(i.json).filter(([k]) => !some.includes(k)) : i.json);
    const seen = new Set();
    return run.list.filter((i) => !seen.has(part(i)) && seen.add(part(i)));
  });

const totals = {
  count: (v) => v.filter((x) => !isEmpty(x)).length,
  countUnique: (v) => unique(v.filter((x) => !isEmpty(x))).length,
  sum: (v) => onList.sum(v.filter((x) => !isEmpty(x))),
  average: (v) => onList.average(v.filter((x) => !isEmpty(x))),
  min: (v) => v.filter((x) => !isEmpty(x)).reduce((a, b) => (b < a ? b : a)),
  max: (v) => v.filter((x) => !isEmpty(x)).reduce((a, b) => (b > a ? b : a)),
  append: (v, f) => (f.empty ? v : v.filter((x) => !isEmpty(x))),
  concatenate: (v, f) => (f.empty ? v : v.filter((x) => !isEmpty(x))).map(written).join(f.with ?? ","),
};
const totalNames = { count: "count", countUnique: "unique_count", sum: "sum", average: "average", min: "min", max: "max", append: "appended", concatenate: "concatenated" };

/** Summarize: totals of the items, for each group. */
export const summarize = (options, make) =>
  items(options, (run) => {
    const { by, values, oneItem } = make(scope(run, 0));
    const sums = (group) => Object.fromEntries(values.map((f) =>
      [`${totalNames[f.total]}_${String(f.field).replaceAll(".", "_")}`, totals[f.total](group.map((i) => get(i.json, f.field)), f)]));
    const given = (group, [field, ...rest], json) => {
      if (!field) return [{ json: { ...json, ...sums(group) }, from: group[0].from }];
      return [...grouped(group, field)].flatMap(([value, some]) => given(some, rest, { ...json, [field]: value }));
    };
    const nested = (group, [field, ...rest]) =>
      field ? Object.fromEntries([...grouped(group, field)].map(([value, some]) => [String(value), nested(some, rest)])) : sums(group);
    return oneItem ? [{ json: nested(run.list, names(by)), from: run.list[0].from }] : given(run.list, names(by), {});
  });
const grouped = (list, field) => list.reduce((all, item) => {
  const value = get(item.json, field);
  return all.set(value, [...(all.get(value) ?? []), item]);
}, new Map());

const answered = (made) =>
  (Array.isArray(made) ? made : made === undefined || made === null ? [] : [made]).map((one) =>
    isObject(one) && isObject(one.json) ? one : { json: isObject(one) ? one : { data: one } });

/** A Code step: `each` runs it once for each item. */
export const code = (options, each, body) =>
  items(options, async (run) => {
    const paired = (list, item) => list.map((one, at) => {
      const pair = isObject(one.pairedItem) ? one.pairedItem.item : one.pairedItem;
      const parent = item ?? run.list[pair ?? (run.list.length === list.length ? at : run.list.length === 1 ? 0 : -1)];
      return { json: one.json, binary: one.binary, from: one.from ?? parent?.from };
    });
    if (!each) return paired(answered(await body(scope(run, 0))));
    return oneByOne(run, async (names, item) => paired(answered(await body(names)).slice(0, 1), item));
  });

/** A step that writes fields on each item: `make` gives what changes. */
export const extend = (options, make) =>
  items(options, (run) => eachItem(run, (s, item) => {
    const made = make(s, item);
    const keeps = (what) => options.keeps === "both" || options.keeps === what;
    if (options.keeps) return { json: { ...(keeps("json") ? item.json : {}), ...made.json }, ...(keeps("binary") ? { binary: item.binary } : {}), from: item.from };
    return { json: { ...item.json, ...made.json }, binary: made.binary ? { ...item.binary, ...made.binary } : item.binary, from: item.from };
  }));

const quoted = (v) => (/[",\n\r]/.test(v) ? `"${v.replaceAll('"', '""')}"` : v);
/** An object inside a row, as columns named by the path to each value. */
const flattened = (o, under = "") =>
  Object.assign({}, ...Object.entries(o).map(([k, v]) => (isObject(v) ? flattened(v, `${under}${k}.`) : { [under + k]: v })));
const columnsOf = (rows) => [...new Set(rows.flatMap((r) => Object.keys(r)))];
/** Items as the rows of a spreadsheet, with its columns in the order they came. */
export const sheet = (items) => {
  const rows = items.map((i) => flattened(i.json));
  return { rows, columns: columnsOf(rows) };
};
/** The rows of a file as items, with no empty cells; without a header, a list by place. */
export const sheetItems = ({ rows, columns, sheet: workbook }, { header = true, empty, texts } = {}) =>
  rows.map((r) => {
    const cells = columns.map((c, at) => [header ? c : at, r[c] ?? ""]).map(([k, v]) => [k, texts ? written(v) : v]);
    if (!header && workbook) return { row: cells.map(([, v]) => (empty || v !== "" ? v : null)) };
    const row = Object.fromEntries(cells.filter(([, v]) => empty || v !== ""));
    return header ? row : { row };
  });
const makers = {
  json: (list) => [JSON.stringify(list.map((i) => i.json)), "application/json", "json"],
  csv: (all) => {
    const { rows, columns } = sheet(all);
    const lines = [columns, ...rows.map((r) => columns.map((c) => r[c]))];
    return [lines.map((l) => l.map((v) => quoted(typeof v === "boolean" ? String(v).toUpperCase() : written(v))).join(",")).join("\n"), "text/csv", "csv"];
  },
};
/** Convert to File: every item in one file, or a file for each. */
export const toFile = (options, how, make) =>
  items(options, (run) => {
    const name = (s, end) => written(make(s).name) || `${how.name ?? "File"}.${end}`;
    if (makers[how.kind] && !how.each) {
      const [body, type, end] = makers[how.kind](run.list);
      return [{ json: {}, binary: { [how.as]: binary(Buffer.from(body).toString("base64"), type, name(scope(run, 0), end)) }, from: run.list[0].from }];
    }
    return eachItem(run, (s, item) => {
      const value = how.kind === "json" ? JSON.stringify(item.json) : written(get(item.json, how.field));
      const [type, end] = { json: ["application/json", "json"], text: ["text/plain", "txt"] }[how.kind] ?? [make(s).type, "bin"];
      const data = how.kind === "binary" ? value.replace(/^data:[^,]*,/, "") : Buffer.from(value).toString("base64");
      return { json: {}, binary: { [how.as]: binary(data, type, name(s, end)) }, from: item.from };
    });
  });
/** The text of a file an item carries. */
export const fileText = (all, name) => Buffer.from(file(all, name).data, "base64").toString();
/** The digest of a text or a file. */
export const digest = (value, kind = "MD5", encoding = "hex") => createHash(kind.toLowerCase()).update(value).digest(encoding);

/** The same, signed with a secret. */
export const signed = (value, secret, kind = "MD5", encoding = "hex") => createHmac(kind.toLowerCase(), String(secret)).update(value).digest(encoding);

/** Stop and Error. */
export const stop = (options, make) =>
  items(options, (run) => {
    throw fail("stopped", written(make(scope(run, 0))) || `Stopped at "${options.name}".`);
  });

/** A short wait, which holds the step; longer ones are `wait` entries of the workflow. */
export const pause = (options, ms) =>
  items(options, async (run) => {
    await new Promise((resolve) => setTimeout(resolve, ms));
    return run.list;
  });

/** The time a long wait ends, for the workflow's `wait`. */
export const until = (options, make) =>
  items({ ...options, idle: { until: "" } }, (run) => ({ items: run.list, until: new Date(make(scope(run, 0), run.ctx.now ?? Date.now())).toISOString() }));

/** A tool's own code: the model reads what it returns. `query` is the text it gave, or all its fields. */
export const tool = (options, body) => async (input, ctx) => {
  ready(options);
  const list = flat(input.items).map(open);
  const run = { options, input, ctx, inputs: [list], list, at: 0, state: {} };
  const query = options.whole ? input.ai : input.ai?.input;
  try {
    return { said: spoken(options, plain(await zones.run(options.zone, () => body(Object.assign(scope(run, 0), { query }))))) };
  } catch (error) {
    throw known(error, "expression_failed");
  }
};

/** The value of an expression with numbers, `+ - * / % ^`, brackets and the usual functions. */
export const calculate = (source) => {
  const wrong = () => fail("expression_failed", `"${source}" is not an expression with numbers.`);
  const marks = String(source).replaceAll("**", "^").match(/\d+(?:\.\d+)?(?:e[+-]?\d+)?|\.\d+|[a-z]+\d*|[-+*/%^(),]|\S/gi) ?? [];
  let at = 0;
  const take = (mark) => marks[at] === mark && ++at > 0;
  const names = { pi: Math.PI, e: Math.E };
  const sum = () => {
    let left = product();
    for (;;) {
      if (take("+")) left += product();
      else if (take("-")) left -= product();
      else return left;
    }
  };
  const product = () => {
    let left = sign();
    for (;;) {
      if (take("*")) left *= sign();
      else if (take("/")) left /= sign();
      else if (take("%")) left %= sign();
      else return left;
    }
  };
  const sign = () => (take("-") ? -sign() : take("+") ? sign() : power());
  const power = () => {
    const base = value();
    return take("^") ? base ** sign() : base;
  };
  const inside = () => {
    const list = [sum()];
    while (take(",")) list.push(sum());
    if (!take(")")) throw wrong();
    return list;
  };
  const value = () => {
    if (take("(")) return inside()[0];
    const mark = (marks[at++] ?? "").toLowerCase();
    if (/^[\d.]/.test(mark)) return Number(mark);
    if (Object.hasOwn(names, mark)) return names[mark];
    if (/^[a-z]+\d*$/.test(mark) && typeof Math[mark] === "function" && take("(")) return Math[mark](...inside());
    throw wrong();
  };
  const made = sum();
  if (at < marks.length || Number.isNaN(made)) throw wrong();
  return String(Number(made.toPrecision(15)));
};

// ---------------------------------------------------------------- what starts a workflow

/** The first items of a workflow: what `make` reads in the request. */
export const start = (options, make) => async (input, ctx) => {
  const made = await make(input, ctx);
  return { items: stamp(options.name, (Array.isArray(made) ? made : [made]).map((one) => (isObject(one?.json) ? one : { json: one ?? {} }))) };
};

/** What a person wrote in a form, under the questions' own words: `[name, question, kind, value?]`. */
export const filled = (given, fields) => {
  const [json, binary] = [{}, {}];
  const carry = (name, f) => {
    binary[name.replace(/\W/g, "_")] = fileOf(f);
    return { filename: f.filename, mimetype: f.contentType, size: f.size };
  };
  for (const [name, question, kind, value] of fields) {
    const said = given?.[name];
    if (kind === "given") json[question] = value;
    else if (kind === "file") json[question] = said ? carry(question, said) : null;
    else if (kind === "files") json[question] = said?.length ? said.map((f, at) => carry(`${question}_${at}`, f)) : null;
    else if (kind === "list") json[question] = said ?? [];
    else if (kind === "number") json[question] = Number(said ?? 0);
    else if (kind !== "one" || said) json[question] = said ?? "";
  }
  return Object.keys(binary).length ? { json, binary } : { json };
};
const fileOf = (f) => binary(f.base64, f.contentType, f.filename);

/** A file an item carries, as the route's answer. */
export const sentFile = (all, name) => {
  const { data, mimeType, fileName } = file(all, name);
  return { status: 200, headers: { "content-type": mimeType, "content-disposition": `attachment; filename*=UTF-8''${encodeURIComponent(fileName ?? "file")}` }, rawBase64: data };
};

/** A page's text without its tags. */
export const plainText = (html) => written(html)
  .replace(/<(style|script)[\s\S]*?<\/\1>/gi, "").replace(/<br\s*\/?>|<\/(p|div|h\d|li|tr|ul|ol)>/gi, "\n").replace(/<\/?[a-z][^>]*>/gi, "")
  .replace(/&(nbsp|lt|gt|quot|#39|amp);/g, (_, name) => ({ nbsp: " ", lt: "<", gt: ">", quot: '"', "#39": "'", amp: "&" })[name])
  .replace(/[ \t]+\n/g, "\n").replace(/\n{3,}/g, "\n\n").trim();

/** A request's headers without what signs the caller in: a run keeps its input. */
export const withoutKeys = (headers) =>
  Object.fromEntries(Object.entries(headers ?? {}).filter(([k]) => !["authorization", "cookie", "x-api-key"].includes(k.toLowerCase())));

/** A schedule's item: the moment, in the parts n8n gives. */
export const moment = (now, zone = "UTC") => {
  const at = new Date(now ?? Date.now());
  const part = (how) => new Intl.DateTimeFormat("en-US", { timeZone: zone, ...how }).format(at);
  return {
    timestamp: at.toISOString(),
    "Readable date": part({ dateStyle: "long", timeStyle: "medium" }),
    "Readable time": part({ timeStyle: "medium" }),
    "Day of week": part({ weekday: "long" }),
    Year: part({ year: "numeric" }),
    Month: part({ month: "long" }),
    "Day of month": part({ day: "2-digit" }),
    Hour: part({ hour: "2-digit", hourCycle: "h23" }),
    Minute: part({ minute: "2-digit" }).padStart(2, "0"),
    Second: part({ second: "2-digit" }).padStart(2, "0"),
    Timezone: zone,
  };
};

// ---------------------------------------------------------------- loops

/** Loop Over Items: the items in batches, one run of the loop's own workflow for each. */
export const batches = (options, size, onlyFirst) => async (input) => {
  const list = flat(input.items);
  const all = onList.chunk(list, Math.max(1, Math.min(size, list.length)));
  const parts = onlyFirst ? all.slice(0, 1) : all;
  return { batches: parts.map((part, run) => ({ run, items: stamp(options.name, part) })) };
};

/** What the loop gave, once every batch ended. */
export const collected = (options) => async (input) => {
  const runs = input.results ?? [];
  const nodes = Object.fromEntries((options.nodes ?? []).map((name) => [name, runs.at(-1)?.nodes?.[name] ?? [[]]]));
  return { items: stamp(options.name, runs.flatMap((r) => flat(r.items))), nodes };
};

/** A loop drawn with arrows: the turns it may take, and what the first one gets. */
export const turns = (options, most) => async (input) => {
  const first = lists(input.in);
  return { turns: some(first) ? Array.from({ length: most }, (_, run) => run) : [], in: first };
};
const lists = (all) => Object.fromEntries(Object.entries(all ?? {}).map(([name, from]) => [name, flat(from)]));
const some = (all) => Object.values(all).some((list) => list.length > 0);

/** What a turn starts with: what the one before it sent back, or what came to the loop. */
export const taken = () => async (input) => ({ in: Object.fromEntries(Object.entries(input.before?.in ?? input.first).map(([name, list]) => [name, list])) });

/** What a turn sends back. The loop ends when it is nothing. */
export const turn = () => async (input) => {
  const back = lists(input.in);
  return { in: back, more: some(back) };
};

/** What the turns gave to the steps after the loop. */
export const ended = (options) => async (input) => {
  const runs = input.results ?? [];
  if (runs.at(-1)?.more) throw fail("stopped", `The loop at "${options.name}" had not ended after ${runs.length} turns.`);
  const outs = options.outs.map((name) => [name, runs.flatMap((run) => flat(run.outs?.[name]))]);
  const nodes = options.nodes.map((name) => [name, runs.at(-1)?.nodes?.[name] ?? [[]]]);
  return { outs: Object.fromEntries(outs), nodes: Object.fromEntries(nodes) };
};

// ---------------------------------------------------------------- services

/** Before a service's Node: `make` gives its input for an item (`call`) and what `results` needs. */
export const prepare = (options, make) => async (input, ctx) => {
  const list = flat(input.items).map(open);
  const run = { options, input, ctx, inputs: [list], list: options.once || options.first ? list.slice(0, 1) : list, at: 0, state: {} };
  const out = { items: [], kept: [], parents: [], failed: [] };
  if (run.list.length) ready(options);
  for (const [at, item] of run.list.entries()) {
    try {
      const { call, keep } = await zones.run(options.zone, () => make(scope(run, at)));
      out.items.push(plain(options.exact ? call : present(call)));
      out.kept.push(plain({ ...keep, ...(options.asked ? { asked: item.json } : {}) }));
      out.parents.push(plain(item.from));
    } catch (thrown) {
      const error = known(thrown, "expression_failed");
      if (!options.onError) throw error;
      out.failed.push({ at, item: refusal(options, item, error.message) });
    }
  }
  // One call with the items of all of them, for a workflow that n8n runs once.
  if (options.together && out.items.length) {
    const [first] = out.items;
    const items = out.items.flatMap((call) => (call.input ?? call).items);
    out.items = [first.input ? { ...first, input: { items } } : { items }];
  }
  return out;
};
/** One place for each page a request may ask for. */
export const pageTurns = (most, otherwise = 100) => {
  const many = Number(most ?? otherwise);
  if (!(many >= 1)) throw fail("expression_failed", "The most pages to ask for must be 1 or more.");
  return Array.from({ length: Math.min(Math.floor(many), 1000) }, (_, at) => at);
};
/** The parameters of the address stay as they are, over the ones of the same name in `query`. */
const addressed = (request, url) => {
  const own = new URL(url).searchParams;
  return { ...request, url, query: Object.fromEntries(Object.entries(request.query ?? {}).filter(([name]) => !own.has(name))) };
};
const updated = (request, { url, query, headers, body }) => {
  const filled = (fields) => present(fields ?? {});
  const next = url ? addressed(request, url) : request;
  return present({
    ...next,
    query: { ...next.query, ...filled(query) },
    headers: { ...next.headers, ...filled(headers) },
    body: isObject(next.body) || Object.keys(filled(body)).length ? { ...next.body, ...filled(body) } : next.body,
  });
};
/** Nothing in it: the page after the last one. */
const isBlank = ({ body }) => isEmpty(body);
/**
 * A request that follows the pages of the answer. Before each page, it makes the request, with what
 * `change` says of it; after it, it says whether another page comes.
 */
export const paged = (options, change, ended) => async (input, ctx) => {
  const list = flat(input.items).map(open);
  const { page, request, before, answers, errors } = input;
  const seen = { body: request.body, headers: request.headers ?? {}, method: request.method, uri: request.url, qs: request.query ?? {} };
  const as = (answer) => answer && { body: answer.body, headers: answer.headers ?? {}, statusCode: answer.status };
  const names = (count, answer) => scope({ options, input, ctx, inputs: [list], list, state: {}, paging: { count, request: seen, response: as(answer) ?? {} } }, 0);
  try {
    if (!answers) {
      if (page > 0 && options.pause) await new Promise((resolve) => setTimeout(resolve, options.pause));
return { requests: [plain(updated(request, await zones.run(options.zone, () => change(names(page, before?.answer)))))] };
    }
    const refused = errors?.[0]?.details;
    if (errors?.length && !(options.until ?? []).includes(refused?.status)) throw fail("call_failed", told(errors[0]).message);
    const answer = refused ? { status: refused.status, headers: {}, body: refused.body } : answers[0];
    const same = page > 0 && JSON.stringify(before?.answer?.body) === JSON.stringify(answer.body) ? (before.same ?? 1) + 1 : 1;
    const said = names(page + 1, answer);
    const last = refused || (await zones.run(options.zone, () => (ended ? ended(said) : isBlank(answer)))) || (options.next && !change(said).url);
    if (!last && same > 3) throw fail("call_failed", "The service gave the same answer 4 times: say on which page it ends.");
    if (!last && !options.limited && page >= 999) throw fail("call_failed", "The service still had pages after 1,000 of them.");
    return { answer: plain(answer), more: !last, same };
  } catch (thrown) {
    throw known(thrown, "expression_failed");
  }
};

/** Without the fields that have no value. */
const present = (o) => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined && v !== null && v !== ""));

/** A failed call, as the step after it reads it: `$json.error.message`. */
const told = ({ code, message, details }) => ({
  name: code ?? "Error",
  message: details?.status ? `${details.status} - ${JSON.stringify(written(details.body))}` : (message ?? "The call failed."),
  ...details,
});

/** After it: the items n8n would have given, read from what the Node answered. */
/** What a step makes of each item before it calls anything: `{ given, from }`. */
export const each = async (options, input, ctx, make) => {
  const list = flat(input.items).map(open);
  const run = { options, input, ctx, inputs: [list], list: options.once ? list.slice(0, 1) : list, at: 0, state: {} };
  if (run.list.length) ready(options);
  const all = [];
  for (const [at, item] of run.list.entries()) {
    try {
      all.push({ given: await zones.run(options.zone, () => make(scope(run, at))), from: plain(item.from) });
    } catch (thrown) {
      throw known(thrown, "expression_failed");
    }
  }
  return all;
};
/** The items such a step ends with, and what a model reads of them when it is a tool. */
export const ending = (options, list, heard) => {
  const outputs = outputsOf(options);
  const items = list.length || !options.always ? list : [{ json: {} }];
  const all = outputs.map((name, at) => [name, stamp(options.name, at === 0 ? items : [], at)]);
  return { ...Object.fromEntries(all), ...(options.says ? { said: spoken(options, plain(heard ?? list.map((item) => item.json))) } : {}) };
};
/** The step between two calls of a service: makes the next one from the answer of the last. */
export const onward = (options, make) => async (input) => {
  const { kept = [], parents = [], items: sent = [] } = input.sent ?? {};
  const made = (input.results ?? []).map((answer, at) => {
    try { return make(answer, { ...kept[at], sent: sent[at] ?? {} }); } catch (thrown) { throw fail("call_failed", thrown?.message ?? String(thrown)); }
  });
  return { items: made.map((one) => plain(present(one.call))), kept: made.map((one, at) => plain({ ...kept[at], ...one.keep })), parents, failed: [] };
};
export const results = (options, read) => async (input) => {
  const { items: sent = [], kept = [], parents = [], failed = [] } = input.sent ?? {};
  const outputs = outputsOf(options);
  const place = outputs.includes("error") ? "error" : outputs[0];
  const refused = new Map((input.errors ?? []).map((error) => [error.index, error]));
  // The items in the order they came: the ones whose call was never made have a place of their own.
  const unmade = new Set(failed.map((one) => one.at));
  const calls = Array.from({ length: sent.length + unmade.size }, (_, at) => at).filter((at) => !unmade.has(at));
  const rows = failed.map(({ at, item }) => ({ at, output: place, item }));
  const add = (at, output, item, from) => rows.push({ at: calls[at], output, item: { ...item, from } });
  for (const [at, answer] of (input.results ?? []).entries()) {
    const error = refused.get(at);
    const { status, body } = error?.details ?? {};
    if (error && !(options.never && status)) {
      if (!options.onError) throw fail("call_failed", error.message);
      for (const from of options.together ? parents : [parents[at]]) add(at, place, { json: { ...kept[at]?.asked, error: told(error) } }, from);
      continue;
    }
    let made;
    try {
      made = read(error ? { status, headers: {}, body } : answer, { ...kept[at], sent: sent[at] ?? {} });
    } catch (thrown) {
      if (!options.onError) throw fail("call_failed", thrown?.message ?? String(thrown));
      add(at, place, { json: { ...kept[at]?.asked, error: told(thrown) } }, parents[at]);
      continue;
    }
    const several = Array.isArray(made) ? made : [made];
    for (const [n, one] of several.entries()) {
      const whole = isObject(one) && (isObject(one.json) || one.binary || (Array.isArray(one.json) && Object.keys(one).length === 1));
      const to = whole && Number.isInteger(one.to) ? one.to : undefined; // the branch a reader chose
      const item = to !== undefined ? { json: one.json, ...(one.binary ? { binary: one.binary } : {}) } : whole ? one : { json: isObject(one) ? one : { data: one } };
      add(at, outputs[to ?? 0], item, one?.from ?? parents[options.together && several.length === parents.length ? n : at]);
    }
  }
  if (options.otherwise && !rows.length && sent.length) add(0, outputs[0], { json: options.otherwise }, parents[0]);
  rows.sort((a, b) => a.at - b.at);
  const made = Object.fromEntries(outputs.map((name) => [name, rows.filter((row) => row.output === name).map((row) => row.item)]));
  if (options.always && parents.length && !Object.values(made).some((l) => l.length)) made[outputs[0]] = [{ json: {}, from: parents[0] }];
  const all = outputs.map((name, at) => [name, stamp(options.name, made[name] ?? [], at)]);
  return { ...Object.fromEntries(all), ...said(options, all) };
};

/** The whole answer of an HTTP call; a text comes under `data`. */
export const whole = ({ status, headers, body }) => ({
  [typeof body === "string" ? "data" : "body"]: body, headers, statusCode: status, statusMessage: STATUS_CODES[status] ?? "",
});
/** Fields whose names are paths: `customer.name` goes inside `customer`. */
export const nested = (fields) => Object.entries(fields).reduce((o, [k, v]) => put(o, k, v), {});

/** What another workflow gives back: its items, each from the one that called it. */
export const called = (out) => flat(out?.items).map(({ json, binary }) => ({ json, binary }));

/** The id inside a Google address, or the last part of another one. */
export const idFromUrl = (value) => {
  const url = written(value);
  return url.match(/\/(?:d|folders)\/([\w-]+)/)?.[1] ?? url.match(/[?&](?:id|gid)=([\w-]+)/)?.[1] ?? url.split(/[?#]/)[0].split("/").filter(Boolean).at(-1);
};
/** A file an item carries, in base64. */
export const file = (binary, name = "data") => {
  const found = binary?.[name];
  if (!found) throw fail("expression_failed", `The item has no file "${name}".`);
  return found;
};
/** A file for an item to carry. */
export const binary = (data, mimeType, fileName) => ({
  data, mimeType: mimeType || "application/octet-stream", ...(fileName ? { fileName } : {}), ...(fileName?.includes(".") ? { fileExtension: fileName.split(".").at(-1) } : {}),
});
const ENDINGS = {
  txt: "text/plain", csv: "text/csv", html: "text/html", xml: "text/xml", md: "text/markdown", json: "application/json", pdf: "application/pdf", zip: "application/zip",
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp", svg: "image/svg+xml", mp3: "audio/mpeg", wav: "audio/wav", ogg: "audio/ogg", mp4: "video/mp4",
};
/** What n8n puts under `this.helpers` for a person's code: a file made, a file read, and a call. */
const helpers = (list) => ({
  prepareBinaryData: async (data, name, type) =>
    binary(Buffer.from(data).toString("base64"), type || ENDINGS[name?.split(".").at(-1).toLowerCase()] || "text/plain", name),
  getBinaryDataBuffer: async (at, name) => Buffer.from(file(list[at]?.binary, name).data, "base64"),
  httpRequest: request,
});
async function request({ method = "GET", url, baseURL, qs, headers, body, json, encoding, returnFullResponse, ignoreHttpStatusErrors, timeout }) {
  const to = new URL(url, baseURL);
  for (const [name, value] of Object.entries(qs ?? {})) for (const one of [value].flat()) if (one !== undefined) to.searchParams.append(name, written(one));
  const own = typeof body === "string" || body === undefined || body === null || Buffer.isBuffer(body) || body instanceof URLSearchParams || body instanceof FormData;
  const typed = new Headers(headers);
  if (!own && !typed.has("content-type")) typed.set("content-type", "application/json");
  if (json && !typed.has("accept")) typed.set("accept", "application/json");
  const form = typed.get("content-type")?.includes("x-www-form-urlencoded");
  const sent = own ? body : form ? new URLSearchParams(body) : JSON.stringify(body);
  const answer = await fetch(to, { method, headers: typed, body: sent ?? undefined, ...(timeout ? { signal: AbortSignal.timeout(timeout) } : {}) });
  const bytes = Buffer.from(await answer.arrayBuffer());
  const read = () => {
    try {
      return JSON.parse(bytes.toString());
    } catch {
      return bytes.toString();
    }
  };
  const data = encoding === "arraybuffer" ? bytes : encoding === "text" ? bytes.toString() : read();
  if (!answer.ok && !ignoreHttpStatusErrors) {
    throw Object.assign(new Error(`Request failed with status code ${answer.status}`), { httpCode: String(answer.status), statusCode: answer.status, response: { status: answer.status, data, body: data } });
  }
  return returnFullResponse ? { body: data, headers: Object.fromEntries(answer.headers), statusCode: answer.status, statusMessage: answer.statusText } : data;
}
/** A file an item carries, as `http/request@1` sends it. */
export const upload = (all, name) => {
  const { data, mimeType, fileName } = file(all, name || "data");
  return { contentBase64: data, contentType: mimeType, ...(fileName ? { filename: fileName } : {}) };
};
/** The item of a file `http/request@1` downloaded: the one that asked for it, with the file beside its others. */
export const downloaded = ({ body, headers, status }, { from, sent }, name, all) => ({
  json: all ? { headers, statusCode: status, statusMessage: STATUS_CODES[status] ?? "" } : from.json,
  binary: { ...from.binary, [name]: binary(body.contentBase64, body.contentType, body.filename ?? lastPart(sent.url)) },
});
const lastPart = (url) => {
  const last = new URL(url).pathname.split("/").at(-1);
  try {
    return decodeURIComponent(last);
  } catch {
    return last;
  }
};
export const list = names;
/** The rows of a statement, with a moment as JavaScript writes it. */
export const sqlRows = ({ rows = [] }) => rows.map((row) => Object.fromEntries(Object.entries(row).map(([k, v]) =>
  [k, typeof v === "string" && /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(\+00:00)?$/.test(v) ? new Date(v.replace(/(\+00:00)?$/, "Z")).toISOString() : v])));
/** The values of `$1`, `$2`: a list, or a text with commas between them. */
export const sqlValues = (given) => (Array.isArray(given) ? given : typeof given === "string" ? given.split(",").map((one) => one.trim()) : [given]);
export { get, isEmpty, parsed as json, put, typed };

/** The body of a form without files. */
export const form = {
  urlencoded: (fields) => {
    const pairs = (v, under) => (v !== null && typeof v === "object"
      ? Object.entries(v).flatMap(([k, one]) => pairs(one, `${under}[${k}]`))
      : [`${encodeURIComponent(under)}=${encodeURIComponent(written(v))}`]);
    return Object.entries(fields).flatMap(([k, v]) => pairs(v, k)).join("&");
  },
};

// ---------------------------------------------------------------- answers

/** Respond to Webhook: its items go on, and `answer` waits for the end of the workflow. */
export const respond = (options, make) =>
  items({ ...options, idle: { answer: [] } }, (run) => ({ items: run.list, answer: [plain(make(scope(run, 0), run.list))] }));

/** What the route answers. */
export const answer = (how) => async (input) => {
  const given = flat(input.answers)[0];
  if (given) return { answer: given };
  if (how.mode === "last") {
    const last = (input.items ?? []).findLast((one) => one?.length) ?? [];
    if (how.data === "noData") return { answer: { status: how.status ?? 200, rawText: "" } };
    const body = how.data === "allEntries" ? last.map((i) => i.json) : (last[0]?.json ?? {});
    const part = how.property ? get(body, how.property) : body;
    return { answer: { status: how.status ?? 200, headers: how.headers ?? {}, body: part } };
  }
  if (how.form) return { answer: { status: how.form.location ? 303 : 200, ...(how.form.location ? { headers: { location: how.form.location }, rawText: "" } : { body: how.form }) } };
  if (how.mode === "node") return { answer: { status: 200, rawText: "" } };
  return { answer: how.text === undefined
    ? { status: how.status ?? 200, headers: how.headers ?? {}, body: { message: "Workflow was started" } }
    : { status: how.status ?? 200, headers: how.headers ?? {}, rawText: how.text } };
};
