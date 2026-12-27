// Texts kept by their meaning: what a step of n8n on a vector store did, around the calls that make
// the vectors and that write or search them. Each step hands the next one `items`, the calls to
// make, and what it has to remember. Written by `blokctl import n8n`; it is yours to change.
import { randomUUID } from "node:crypto";
import { each, ending, json, written } from "../lib/items.mjs";

const fail = (code, message) => Object.assign(new Error(message), { code });
const isObject = (v) => v !== null && typeof v === "object" && !Array.isArray(v);
/** How many texts go in one call. */
const BATCH = 100;
const batches = (list) => Array.from({ length: Math.ceil(list.length / BATCH) }, (_, at) => list.slice(at * BATCH, (at + 1) * BATCH));

// ---------------------------------------------------------------- the texts

/** The texts inside a value, each one a document of its own. */
const texts = (value) => (typeof value === "string" ? [value] : value !== null && typeof value === "object" ? Object.values(value).flatMap(texts) : []);
const about = (blobType, more) => ({ source: "blob", blobType, ...more });
const lined = (all, blobType) => all.map((text, at) => ({ text, metadata: about(blobType, { line: at + 1 }) }));
const fromValue = (value) =>
  typeof value === "string" ? [{ text: value, metadata: about("text/plain") }] : isObject(value) || Array.isArray(value) ? lined(texts(value), "application/json") : [{ text: written(value), metadata: about("text/plain") }];

const KINDS = { pdf: "application/pdf", docx: "application/vnd.openxmlformats-officedocument.wordprocessingml.document", csv: "text/csv", json: "application/json", txt: "text/plain", md: "text/markdown" };
const isRead = (type) => type === KINDS.pdf || type === KINDS.docx;
/** The rows of a CSV, each as `column: value` lines. */
const rowsOf = (source) => {
  const rows = [[""]];
  let quoted = false;
  for (let at = 0; at < source.length; at++) {
    const [c, row] = [source[at], rows.at(-1)];
    if (quoted && c === '"' && source[at + 1] === '"') row[row.length - 1] += source[++at];
    else if (c === '"') quoted = !quoted;
    else if (!quoted && c === ",") row.push("");
    else if (!quoted && c === "\n") rows.push([""]);
    else if (quoted || c !== "\r") row[row.length - 1] += c;
  }
  const [names, ...all] = rows.filter((row) => row.length > 1 || row[0] !== "");
  return all.map((row) => names.map((name, at) => `${name.trim()}: ${(row[at] ?? "").trim()}`).join("\n"));
};
/** A file as texts; `read` holds one that another Node takes the text from. */
const fromFile = (file, as) => {
  const ending = written(file.fileName).split(".").at(-1).toLowerCase();
  const said = written(file.mimeType).split(";")[0];
  const type = KINDS[as] ?? (said && said !== "application/octet-stream" ? said : (KINDS[ending] ?? "text/plain"));
  if (isRead(type)) return [{ read: file.data, metadata: about(type) }];
  const text = Buffer.from(file.data, "base64").toString();
  if (type === KINDS.csv) return lined(rowsOf(text), type);
  if (type === KINDS.json) return lined(texts(json(text, "The file")), type);
  if (type.startsWith("text/")) return [{ text, metadata: about(type) }];
  throw fail("expression_failed", `A file of the type "${type}" has no text to keep.`);
};

// ---------------------------------------------------------------- in pieces

const MARKDOWN = ["\n## ", "\n### ", "\n#### ", "\n##### ", "\n###### ", "```\n\n", "\n\n***\n\n", "\n\n---\n\n", "\n\n___\n\n"];
const WORDS = ["\n\n", "\n", " ", ""];
/** Parts put together again up to `size`, each piece starting with the last `overlap` of the one before. */
const together = (parts, joint, { size, overlap }) => {
  const [out, held] = [[], []];
  let length = 0;
  const add = () => {
    const text = held.join(joint).trim();
    if (text) out.push(text);
  };
  for (const part of parts) {
    const next = () => length + part.length + held.length * joint.length;
    if (next() > size && held.length) {
      add();
      while (length > overlap || (next() > size && length > 0)) length -= held.shift().length;
    }
    held.push(part);
    length += part.length;
  }
  add();
  return out;
};
const parts = (text, joint) => text.split(joint).filter((part) => part !== "");
/** Cuts at the widest separator the text has, and what is still too long at the next one. */
const recursive = (text, how, separators) => {
  const at = Math.max(0, separators.findIndex((one) => one === "" || text.includes(one)));
  const [joint, rest] = [separators[at], separators.slice(at + 1)];
  const [out, fits] = [[], []];
  const flush = () => out.push(...together(fits.splice(0), joint, how));
  for (const part of parts(text, joint)) {
    if (part.length < how.size) {
      fits.push(part);
      continue;
    }
    flush();
    out.push(...(rest.length ? recursive(part, how, rest) : [part]));
  }
  flush();
  return out;
};
/** About what a model counts as tokens: short words whole, long ones in pieces. */
const byTokens = (text, { size, overlap }) => {
  const tokens = text.match(/ ?\p{L}{1,7}| ?\p{N}{1,3}| ?[^\s\p{L}\p{N}]+|\s+(?!\S)|\s/gu) ?? [];
  const out = [];
  for (let at = 0; at < tokens.length; at += Math.max(1, size - overlap)) {
    out.push(tokens.slice(at, at + size).join(""));
    if (at + size >= tokens.length) break;
  }
  return out;
};
const cut = (text, { kind, separator, ...given }) => {
  const how = { size: Number(given.size), overlap: Number(given.overlap) };
  if (how.overlap > how.size) throw fail("expression_failed", "The pieces of the text cannot overlap more than their size.");
  if (kind === "tokens") return byTokens(text, how);
  if (kind === "character") return together(parts(text, separator), separator, how);
  return recursive(text, how, kind === "markdown" ? [...MARKDOWN, ...WORDS] : WORDS);
};
const lines = (text) => text.split("\n").length;
/** A document in pieces, each with the lines it came from. */
const pieces = ({ text, metadata, own, split, from }) => {
  let at = -1;
  return cut(text, split).map((piece) => {
    at = text.indexOf(piece, at + 1);
    const first = lines(text.slice(0, Math.max(0, at)));
    return { text: piece, metadata: { ...metadata, loc: { lines: { from: first, to: first + lines(piece) - 1 } }, ...own }, from };
  });
};

/** The calls that make the vectors of some texts. */
const embedding = ({ flat, ...embed }, all) => batches(all).map((list) => ({ ...embed, inputs: list.map((text) => (flat ? text.replaceAll("\n", " ") : text)) }));
const vectorsOf = (input) => (input.results ?? []).flatMap((one) => one.vectors);

/** The items as documents: `{ value | files, as, metadata, split, embed, to }` says how. */
export const documents = (options, make) => async (input, ctx) => {
  const all = await each(options, input, ctx, make);
  const docs = all.flatMap(({ given, from }) => {
    const found = given.files ? given.files.flatMap((file) => fromFile(file, given.as)) : fromValue(given.value);
    return found.map((one) => ({ ...one, own: given.metadata, split: given.split, from }));
  });
  const { embed, to } = all[0]?.given ?? {};
  if (!options.reads) return chunked({ docs, embed, to });
  const files = docs.filter((doc) => doc.read !== undefined);
  return { items: files.map((doc) => ({ contentBase64: doc.read })), held: { docs: docs.map(({ read, ...doc }) => doc), embed, to } };
};
const chunked = ({ docs, embed, to }) => {
  const all = docs.flatMap(pieces);
  return { items: all.length ? embedding(embed, all.map((doc) => doc.text)) : [], held: { docs: all, to } };
};
/** The same, once the files were read. */
export const chunks = () => async (input) => {
  const read = [...(input.results ?? [])];
  const { docs, ...held } = input.sent.held;
  const found = docs.map((doc) => {
    if (doc.text !== undefined) return doc;
    const { text, pageCount } = read.shift();
    return { ...doc, text, metadata: { ...doc.metadata, ...(pageCount ? { pdf: { totalPages: pageCount } } : {}) } };
  });
  return chunked({ ...held, docs: found });
};

// ---------------------------------------------------------------- the stores

/** Fields inside fields as `a.b`, for a store that keeps only flat ones. */
const flatten = (value, under = "") =>
  Object.entries(value).flatMap(([name, one]) => {
    if (one === null || one === undefined) return [];
    if (isObject(one)) return flatten(one, `${under}${name}.`);
    const fits = !Array.isArray(one) || one.every((x) => typeof x === "string");
    return [[`${under}${name}`, fits ? one : JSON.stringify(one)]];
  });
/** Qdrant's own filter as the fields that must be equal, which is what its Node takes. */
const equals = (filter) => {
  const { must = [], ...others } = json(filter, "The filter") ?? {};
  const one = (c) => c.key !== undefined && (c.match?.value !== undefined || Array.isArray(c.match?.any));
  if (Object.keys(others).length || ![must].flat().every(one)) throw fail("expression_failed", "The filter asks for more than fields that are equal: write it for qdrant/query@1.");
  return Object.fromEntries([must].flat().map((c) => [c.key, c.match.value ?? c.match.any]));
};
const some = (filter) => (filter && Object.keys(filter).length ? { filter } : {});

const STORES = {
  supabase: {
    write: ({ table }, docs) => ({ table, rows: docs.map((d) => ({ content: d.text, embedding: d.vector, metadata: d.metadata })) }),
    search: ({ query }, vector, { topK, filter }) => ({ function: query, args: { query_embedding: vector, filter: filter ?? {}, match_count: topK }, repeatable: true }),
    read: (out) => (out.result ?? []).map((r) => ({ text: r.content, metadata: r.metadata, score: r.similarity })),
  },
  qdrant: {
    write: ({ collection, content, metadata }, docs) => ({ collection, items: docs.map((d) => ({ id: randomUUID(), vector: d.vector, metadata: { [content]: d.text, [metadata]: d.metadata } })) }),
    search: ({ collection }, vector, { topK, filter }) => ({ collection, vector, topK, ...some(filter && equals(filter)) }),
    read: (out, { content, metadata }) => out.matches.map((m) => ({ text: m.metadata[content] ?? "", metadata: m.metadata[metadata] ?? {}, score: m.score })),
  },
  pinecone: {
    write: ({ namespace }, docs) => ({ namespace, items: docs.map((d) => ({ id: randomUUID(), vector: d.vector, metadata: Object.fromEntries([...flatten(d.metadata), ["text", d.text]]) })) }),
    search: ({ namespace }, vector, { topK, filter }) => ({ namespace, vector, topK, ...some(filter) }),
    read: (out) => out.matches.map(({ score, metadata: { text = "", ...metadata } }) => ({ text, metadata, score })),
  },
  pgvector: {
    write: (_, docs) => ({ rows: JSON.stringify(docs.map((d) => ({ id: randomUUID(), text: d.text, metadata: d.metadata, vector: JSON.stringify(d.vector) }))) }),
    search: (_, vector, { topK, filter }) => ({ vector: JSON.stringify(vector), topK, filter: JSON.stringify(filter ?? {}) }),
    read: (out) => out.rows.map((r) => ({ text: r.content ?? "", metadata: json(r.metadata, "The metadata") ?? {}, score: Number(r.score) })),
  },
};

/** The calls that write the documents, now that each has its vector. */
export const rows = (_, store) => async (input) => {
  const vectors = vectorsOf(input);
  const { docs, to } = input.sent.held;
  const calls = batches(docs.map((doc, at) => ({ ...doc, vector: vectors[at] })));
  return { items: calls.map((some) => STORES[store].write(to, some)), held: { docs } };
};
const kept = (docs) => docs.map(({ text, metadata, from }) => ({ json: { metadata, pageContent: text }, from }));
/** What a step that writes gives: the documents it wrote. */
export const stored = (options) => async (input) => ending(options, kept(input.sent.held.docs));

// ---------------------------------------------------------------- searching

/** The items as questions: `{ text, topK, filter, metadata, embed, to }`, and what follows the search. */
export const questions = (options, make) => async (input, ctx) => {
  const all = await each(options, input, ctx, make);
  const asks = all.map(({ given: { embed, ...ask }, from }) => {
    const text = written(ask.text);
    if (text.trim() === "") throw fail("expression_failed", "There is nothing to search for: the text is empty.");
    return { ...ask, text, topK: Number(ask.topK), from };
  });
  return { items: all.flatMap(({ given }, at) => embedding(given.embed, [asks[at].text])), held: { asks } };
};
/** The calls that search, now that each question has its vector. */
export const searches = (_, store) => async (input) => {
  const vectors = vectorsOf(input);
  const { asks } = input.sent.held;
  return { items: asks.map((ask, at) => STORES[store].search(ask.to, vectors[at], ask)), held: { asks } };
};
/** The questions with what was found for each, by the store or by who ranked it again. */
const answers = (input, store) => {
  const { asks } = input.sent.held;
  if (store === "asks") return asks;
  if (store !== "ranked") return asks.map((ask, at) => ({ ...ask, docs: STORES[store].read(input.results[at], ask.to) }));
  const ranked = [...input.results];
  return asks.map((ask) => ({ ...ask, docs: ask.docs.length ? ranked.shift().results.map((r) => ({ ...ask.docs[r.index], score: r.score })) : [] }));
};
const document = ({ metadata }, doc) => ({ pageContent: doc.text, ...(metadata === false ? {} : { metadata: doc.metadata }) });
/** What a step that searches gives: a document and its score for each one found. */
export const found = (options, store) => async (input) => {
  const all = answers(input, store).flatMap((ask) => ask.docs.map((doc) => ({ document: document(ask, doc), score: doc.score, from: ask.from })));
  return ending(options, all.map(({ from, ...one }) => ({ json: one, from })), all.map((one) => one.document));
};
/** The calls that put what was found in a better order. */
export const ranking = (_, store) => async (input) => {
  const asks = answers(input, store);
  const calls = asks.filter((ask) => ask.docs.length).map(({ rank, text, docs }) => ({ model: rank.model, query: text, documents: docs.map((doc) => doc.text), topN: Math.min(rank.topN, docs.length) }));
  return { items: calls, held: { asks } };
};
/** The questions as a model reads them, with what was found. */
export const contexts = (_, store) => async (input) => {
  const asks = answers(input, store);
  const read = (ask) => ask.docs.map((doc) => doc.text).join("\n\n");
  const calls = asks.map(({ answer: { system, ...model }, ...ask }) => ({ ...model, system: system.replaceAll("{context}", () => read(ask)), messages: [{ role: "user", content: ask.text }] }));
  return { items: calls, held: { asks: asks.map(({ from }) => ({ from })) } };
};
/** What the model answered; `wrap` puts it in the field the step gave. */
export const replies = (options, wrap) => async (input) => {
  const { asks } = input.sent.held;
  const all = input.results.map(({ text }, at) => ({ json: wrap(text), from: asks[at].from }));
  return ending(options, all, input.results.map(({ text }) => text).join("\n\n"));
};

// ---------------------------------------------------------------- n8n's own memory, in a table

const numbers = (text) => {
  const bytes = Buffer.from(text, "base64");
  return new Float32Array(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.length));
};
const PAGE = 200;
/** Writes the documents in the table `n8n_vectors`; `clear` empties their store first. */
export const remember = (options) => async (input, ctx) => {
  const vectors = vectorsOf(input);
  const { docs, to } = input.sent.held;
  const write = docs.map((doc, at) => ({
    sql: "INSERT INTO n8n_vectors (id, store, content, metadata, embedding) VALUES ($1, $2, $3, $4, $5) ON CONFLICT (id) DO NOTHING",
    params: [`${ctx.stepKey ?? randomUUID()}:${String(at).padStart(8, "0")}`, to.store, doc.text, JSON.stringify(doc.metadata), Buffer.from(new Float32Array(vectors[at]).buffer).toString("base64")],
  }));
  const clear = to?.clear ? [{ sql: "DELETE FROM n8n_vectors WHERE store = $1", params: [to.store] }] : [];
  if (clear.length || write.length) await ctx.sql([...clear, ...write]);
  return ending(options, kept(docs));
};
/** Searches that table, a page of it at a time, and does what comes after a search. */
export const recall = (options, next) => async (input, ctx) => {
  const vectors = vectorsOf(input);
  const asks = [];
  for (const [at, ask] of input.sent.held.asks.entries()) asks.push({ ...ask, docs: await nearest(ctx, ask, vectors[at]) });
  return { found, ranking, contexts }[next](options, "asks")({ sent: { held: { asks } } });
};
const nearest = async (ctx, { to, topK, filter }, vector) => {
  const wanted = Object.entries(filter ?? {});
  const size = Math.hypot(...vector);
  let [best, last] = [[], ""];
  for (;;) {
    const { rows: page } = await ctx.sql(`SELECT id, metadata, embedding FROM n8n_vectors WHERE store = $1 AND id > $2 ORDER BY id LIMIT ${PAGE}`, [to.store, last]);
    for (const row of page) {
      const metadata = JSON.parse(row.metadata);
      if (!wanted.every(([name, value]) => metadata[name] === value)) continue;
      const other = numbers(row.embedding);
      if (other.length !== vector.length) throw fail("expression_failed", `The store "${to.store}" was written with another model: its vectors have ${other.length} numbers, not ${vector.length}.`);
      const dot = other.reduce((sum, x, n) => sum + x * vector[n], 0);
      best.push({ id: row.id, metadata, score: dot / (size * Math.hypot(...other) || 1) });
    }
    best = best.sort((a, b) => b.score - a.score).slice(0, topK);
    if (page.length < PAGE) break;
    last = page.at(-1).id;
  }
  const out = [];
  for (const { id, metadata, score } of best) {
    const { rows: [row] } = await ctx.sql("SELECT content FROM n8n_vectors WHERE id = $1", [id]);
    if (row) out.push({ text: row.content, metadata, score });
  }
  return out;
};
