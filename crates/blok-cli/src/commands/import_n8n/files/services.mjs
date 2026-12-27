// What the steps that call a service need to turn n8n's own fields into a Node's input.
// Written by `blokctl import n8n`; it is yours to change.
import { file, filled, json, list, plainText, typed, upload, written } from "../lib/items.mjs";

/** The row a "map each column" field makes: the columns written there, or the item itself. */
export const row = (columns, item) =>
  Object.fromEntries(Object.entries(columns?.mappingMode === "autoMapInputData" || !columns ? item : (columns.value ?? {}))
    .filter(([name, value]) => value !== undefined && value !== null && name !== "row_number"));

/** The row's cells in the order the sheet's columns had when the workflow was exported. */
export const cells = (columns, item) => {
  const values = row(columns, item);
  const order = columns?.order?.length ? columns.order : Object.keys(values);
  const cell = (v) => (v === undefined || v === null ? "" : typeof v === "object" ? JSON.stringify(v) : v);
  return order.map((name) => cell(values[name]));
};

/** `{ fieldValues: [{ fieldId, fieldValue }] }` as an object, or the item itself. */
export const fields = (p, item) =>
  p.dataToSend === "autoMapInputData" ? without(item, list(p.inputsToIgnore))
    : Object.fromEntries((p.fieldsUi?.fieldValues ?? []).map((f) => [f.fieldId, f.fieldValue]));
export const without = (o, names) => Object.fromEntries(Object.entries(o).filter(([k]) => !names.includes(k)));

/** Supabase's conditions as the filters its Nodes take. */
export const filters = (p) => (p.filters?.conditions ?? []).map((f) => `${f.keyName}=${f.condition ?? "eq"}.${written(f.keyValue)}`);

const plain = (content) => [{ text: { content: written(content).slice(0, 2000) } }];
const many = (v) => (Array.isArray(v) ? v : list(v)).map((name) => ({ name }));
const numbers = (v) => (v === undefined || v === null || v === "" ? null : Number(v));
const notion = {
  title: (f) => ({ title: plain(f.title) }),
  rich_text: (f) => ({ rich_text: plain(f.textContent) }),
  number: (f) => ({ number: numbers(f.numberValue) }),
  select: (f) => ({ select: f.selectValue ? { name: f.selectValue } : null }),
  status: (f) => ({ status: f.statusValue ? { name: f.statusValue } : null }),
  multi_select: (f) => ({ multi_select: many(f.multiSelectValue ?? []) }),
  checkbox: (f) => ({ checkbox: typed.boolean(f.checkboxValue) }),
  url: (f) => ({ url: f.urlValue || null }),
  email: (f) => ({ email: f.emailValue || null }),
  phone_number: (f) => ({ phone_number: f.phoneValue || null }),
  relation: (f) => ({ relation: list(f.relationValue ?? []).map((id) => ({ id })) }),
  people: (f) => ({ people: list(f.peopleValue ?? []).map((id) => ({ id })) }),
  date: (f) => {
    const start = f.range ? f.dateStart : f.date;
    const day = (v) => (f.includeTime === false ? written(v).slice(0, 10) : written(v));
    return { date: start ? { start: day(start), ...(f.range && f.dateEnd ? { end: day(f.dateEnd) } : {}) } : null };
  },
};
/** Notion's properties from n8n's list of them (`Status|status`). */
export const properties = (ui, title) => {
  const made = (ui?.propertyValues ?? []).flatMap((f) => {
    const at = f.key.lastIndexOf("|");
    const make = notion[f.key.slice(at + 1)];
    return make ? [[f.key.slice(0, at), make(f)]] : [];
  });
  const named = made.some(([, value]) => value.title);
  return Object.fromEntries(title && !named ? [["title", { title: plain(title) }], ...made] : made);
};
const value = (p) => {
  const v = p?.[p.type];
  if (p?.type === "title" || p?.type === "rich_text") return v.map((t) => t.plain_text ?? t.text?.content ?? "").join("");
  if (p?.type === "select" || p?.type === "status") return v?.name ?? null;
  if (p?.type === "multi_select") return v.map((o) => o.name);
  if (p?.type === "relation" || p?.type === "people") return v.map((o) => o.id);
  if (p?.type === "formula") return v?.[v.type] ?? null;
  return v ?? null;
};
/** A Notion page as n8n's short form of it: `property_<name>` beside `id`, `name` and `url`. */
export const page = (one) => {
  const named = Object.entries(one.properties ?? {});
  const title = named.find(([, p]) => p.type === "title");
  return {
    id: one.id,
    name: title ? value(title[1]) : "",
    url: one.url,
    ...Object.fromEntries(named.map(([name, p]) => [`property_${name.toLowerCase().replaceAll(" ", "_")}`, value(p)])),
  };
};

/** A moment for Google Calendar: a day alone, or a time with its zone. */
export const when = (v, wholeDay, zone) =>
  v === undefined || v === "" ? undefined : wholeDay === "yes" || wholeDay === true ? { date: written(v).slice(0, 10) } : { dateTime: written(v), ...(zone ? { timeZone: zone } : {}) };

/** An e-mail's body, in the field its kind says. */
export const mail = (body, kind) => (kind === "text" ? { text: written(body) } : { html: written(body) });
/** The files an e-mail sends, from the item that carries them. */
export const attachments = (names, binary) => {
  const found = list(names).map((name) => binary?.[name]).filter(Boolean);
  return found.length ? found.map((f) => ({ filename: f.fileName ?? "file", contentBase64: f.data, contentType: f.mimeType })) : undefined;
};

/** The messages of a model step: the system's text apart, the others in order. */
export const conversation = (messages) => {
  const all = messages.filter((m) => m && written(m.content ?? m.message) !== "").map((m) => ({ role: m.role ?? "user", content: written(m.content ?? m.message) }));
  const system = all.filter((m) => m.role === "system").map((m) => m.content).join("\n\n");
  const rest = all.filter((m) => m.role !== "system");
  return rest.length ? { ...(system ? { system } : {}), messages: rest } : { messages: [{ role: "user", content: system }] };
};
/** A JSON Schema from an example of the answer. */
export const shape = (example) => shapeOf(json(example, "The example"));
const shapeOf = (v) => {
  if (Array.isArray(v)) return { type: "array", items: v.length ? shapeOf(v[0]) : {} };
  if (v !== null && typeof v === "object") {
    return { type: "object", properties: Object.fromEntries(Object.entries(v).map(([k, x]) => [k, shapeOf(x)])), required: Object.keys(v), additionalProperties: false };
  }
  return { type: v === null ? "string" : typeof v };
};
/** A model answers an object, so a list or a single value goes inside one. */
export const inside = (schema) => {
  const s = json(schema, "The schema");
  return s.type === "object" || s.properties ? s : { type: "object", properties: { items: s }, required: ["items"], additionalProperties: false };
};
/** The object a model answered. */
export const answered = (out, wrapped) => {
  const found = out.json ?? json(out.text.replace(/^\s*```(?:json)?\s*|\s*```\s*$/g, ""), "The model's answer");
  return wrapped ? found.items : found;
};

// A model that sorts a text, or makes it short.
/** The instructions with the list of categories in their place. */
export const naming = (text, names) => written(text).replaceAll("{categories}", names.join(", "));
/** The text a model reads: a step with none has nothing to ask. */
export const needed = (text) => {
  if (!written(text).trim()) throw Object.assign(new Error("There is no text for the model to read."), { code: "expression_failed" });
  return written(text);
};
/** What each category is for, and how many a text may have. */
export const sorting = (kinds, many) =>
  `\n\n${kinds.map(({ name, about }) => `- ${name}${about ? `: ${about}` : ""}`).join("\n")}\n\n${many ? "Give every category that fits" : "Give the one category that fits best"}, by its exact name. Give an empty list when none fits.`;
export const sorted = (names) => ({ type: "object", properties: { categories: { type: "array", items: { type: "string", enum: names } } }, required: ["categories"], additionalProperties: false });
/** The item, in the output of each category it got; with `other`, in the last one when it got none. */
export const sortedInto = (out, { names, item }, many, other) => {
  const got = names.flatMap((name, to) => (answered(out).categories.includes(name) ? [to] : []));
  const all = got.length || !other ? got.slice(0, many ? undefined : 1) : [names.length];
  return all.map((to) => ({ ...item, to }));
};
export const feeling = (names) => ({
  type: "object", required: ["sentiment", "strength", "confidence"], additionalProperties: false,
  properties: {
    sentiment: { type: "string", enum: names },
    strength: { type: "number", description: "How strong the feeling is, from 0 to 1." },
    confidence: { type: "number", description: "How sure you are, from 0 to 1." },
  },
});
/** The item with its feeling, in the output of that feeling. */
export const felt = (out, { names, item }, detailed) => {
  const { sentiment: category, strength, confidence } = answered(out);
  const to = names.indexOf(category);
  if (to < 0) throw Object.assign(new Error(`The model answered "${category}", which is none of: ${names.join(", ")}.`), { code: "expression_failed" });
  return { ...item, json: { ...item.json, sentimentAnalysis: { category, ...(detailed ? { strength, confidence } : {}) } }, to };
};
/** A question about a text, which goes where `{text}` is. */
export const telling = (prompt, text) => written(prompt).replaceAll("{text}", () => text);
/** Every text inside a value, in its order. */
export const allTexts = (v) => (typeof v === "string" ? [v] : v && typeof v === "object" ? Object.values(v).map(allTexts) : []).flat().filter(Boolean).join("\n\n");
/** The words of a file of text. */
export const textOf = (binary, name) => {
  const { data, mimeType = "" } = file(binary, name);
  if (/pdf|^image|^audio|^video|officedocument/.test(mimeType)) throw Object.assign(new Error(`"${name}" is a ${mimeType}, not a text: read it first, a PDF with pdf/extract-text@1.`), { code: "not_translated" });
  return Buffer.from(data, "base64").toString();
};

// Files: what n8n kept on its own disk is in a bucket.
/** The key of a file, from the path it had on the disk. */
export const place = (path) => written(path).replaceAll("\\", "/").replace(/^[a-z]:/i, "").replace(/^\/home\/node\/\.n8n-files\//, "").replace(/^(\.?\/)+/, "");
const TYPES = {
  txt: "text/plain", csv: "text/csv", html: "text/html", htm: "text/html", md: "text/markdown", xml: "application/xml", json: "application/json", pdf: "application/pdf",
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp", svg: "image/svg+xml", mp3: "audio/mpeg", ogg: "audio/ogg", wav: "audio/wav",
  mp4: "video/mp4", mov: "video/quicktime", webm: "video/webm", zip: "application/zip",
  xlsx: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", docx: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
};
/** The item of a file read from the bucket. */
export const stored = (out, { as, name, type }) => {
  const ending = name.includes(".") ? name.split(".").at(-1).toLowerCase() : undefined;
  const mimeType = type ?? TYPES[ending] ?? "application/octet-stream";
  const units = ["B", "kB", "MB", "GB"];
  const unit = out.size < 1 ? 0 : Math.min(3, Math.floor(Math.log10(out.size) / 3));
  const fileSize = `${Number((out.size / 1000 ** unit).toPrecision(3))} ${units[unit]}`;
  const about = { mimeType, fileType: mimeType.match(/^(image|audio|video)|(json|pdf|html)$|^(text)/)?.[0], fileName: name, fileExtension: ending, fileSize };
  return { json: about, binary: { [as || "data"]: { data: out.base64, ...about } } };
};
/** How many bytes a file in base64 has. */
export const bytes = (base64) => Buffer.byteLength(base64, "base64");

/** An object without its empty fields. */
export const present = (o) => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined && v !== null && v !== ""));
/** A moment, from a text, a number of milliseconds or a date. */
export const instant = (v) => {
  const at = new Date(typeof v === "number" || /^\d{11,}$/.test(v) ? Number(v) : written(v));
  if (Number.isNaN(at.getTime())) throw Object.assign(new Error(`"${written(v)}" is not a date.`), { code: "expression_failed" });
  return at;
};

/** The type of a recording, when its file says one of sound or video. */
export const sound = (f) => (/^(audio|video)\//.test(f.mimeType ?? "") ? f.mimeType : undefined);
/** Its name, when it ends as a file's does: the service reads the format there. */
export const soundName = (f) => (/^[^/\\]{1,200}\.[A-Za-z0-9]{2,5}$/.test(f.fileName ?? "") ? f.fileName : undefined);
/** The images a question to a model is about: by address, or files of the item. */
export const pictures = (p, binary) =>
  p.inputType === "base64"
    ? list(p.binaryPropertyName || "data").map((name) => ({ contentBase64: file(binary, name).data, contentType: file(binary, name).mimeType }))
    : list(p.imageUrls).map((url) => ({ url }));

/** A call of Facebook's Graph API. */
export const graph = (p, binary) => {
  const { fields, queryParameters, queryParametersJson } = p.options ?? {};
  const named = (fields?.field ?? []).map((f) => f.name).join(",");
  const query = {
    ...(named ? { fields: named } : {}),
    ...Object.fromEntries((queryParameters?.parameter ?? []).map((one) => [one.name, written(one.value)])),
    ...(queryParametersJson ? json(queryParametersJson, "The query") : {}),
  };
  const parts = [p.graphApiVersion, p.node, p.edge].map((part) => written(part).trim().replace(/^\/+|\/+$/g, "")).filter(Boolean);
  // "photo:data" sends the file "data" as the field "photo".
  const [field, name] = written(p.binaryPropertyName || "data").split(":");
  return {
    method: p.httpRequestMethod ?? "GET", url: `https://${p.hostUrl ?? "graph.facebook.com"}/${parts.join("/")}`, query,
    ...(p.sendBinaryData ? { form: { [name ? field : "file"]: upload(binary, name ?? field) } } : {}),
  };
};
const PERPLEXITY = { frequencyPenalty: "frequency_penalty", maxTokens: "max_tokens", presencePenalty: "presence_penalty", returnImages: "return_images", returnRelatedQuestions: "return_related_questions", searchRecency: "search_recency_filter", temperature: "temperature", topK: "top_k", topP: "top_p" };
/** The options of a question to Perplexity, as its API names them. */
export const perplexed = (options) => Object.fromEntries(Object.entries(options ?? {}).filter(([name]) => PERPLEXITY[name]).map(([name, v]) => [PERPLEXITY[name], v]));

/** What fills in a template of WhatsApp. */
export const templated = (ui) => {
  const said = (one) => (one.type && one.type !== "text" ? one : { type: "text", text: written(one.text) });
  const all = (ui?.component ?? []).map((c) => {
    const type = c.type ?? "body";
    const given = (c.bodyParameters ?? c.headerParameters ?? c.buttonParameters)?.parameter;
    return { type, ...(type === "button" ? { sub_type: c.sub_type, index: written(c.index ?? 0) } : {}), parameters: [given ?? []].flat().map(said) };
  });
  return all.length ? all : undefined;
};
/** Notion's blocks from n8n's list of them. */
export const blocks = (ui) => {
  const all = (ui?.blockValues ?? []).map((b) => {
    const type = b.type ?? "paragraph";
    if (type === "image") return { type, image: { type: "external", external: { url: b.url } } };
    const said = b.richText ? (b.text?.text ?? []).map((t) => ({ type: "text", text: { content: written(t.text).slice(0, 2000) } })) : plain(b.textContent ?? b.title);
    return { type, [type]: { rich_text: said, ...(type === "to_do" ? { checked: b.checked === true } : {}) } };
  });
  return all.length ? all : undefined;
};

// An agent: n8n's node as an input of workflows/agents/answer@1.
/** `session` is the conversation's key, and `window` how many of the exchanges before it the model reads. */
export const asking = (p) => {
  const { system, messages } = conversation(p.messages);
  if ("session" in p && isNothing(p.session)) throw Object.assign(new Error("There is no session id: the memory needs one for each conversation."), { code: "expression_failed" });
  const shape = p.schema ? `Answer with JSON alone, no other text, which fits this JSON Schema: ${JSON.stringify(p.schema)}` : "";
  return {
    agent: p.agent.slice(0, 100),
    ...("session" in p ? { conversation: `${p.agent}:${written(p.session).trim()}`.slice(0, 200), memory: Math.min(100, Number(p.window) + 1) } : {}),
    text: messages.at(-1).content,
    instructions: [system ?? "You are a helpful assistant", shape].filter(Boolean).join("\n\n"),
    model: p.model, tools: p.tools, maxTurns: p.maxTurns, maxTokens: p.maxTokens,
  };
};
const isNothing = (value) => written(value).trim() === "";
/** What the agent said. */
export const spoken = ({ outcome, text, reason }) => {
  if (outcome === "answered") return text;
  if (outcome === "too_many_turns") return "Agent stopped due to max iterations.";
  throw Object.assign(new Error(reason ?? `The agent ended with "${outcome}".`), { code: "call_failed" });
};

// Asking a person: n8n's "send and wait" as an input of workflows/approvals/ask@1.
const UNITS = { minutes: "m", hours: "h", days: "d" };
const KINDS = { textarea: "textarea", email: "email", number: "number", date: "date", dropdown: "select", radio: "select" };
/** How long the question stays open: a year when n8n waited for ever. */
const openFor = (limit) => {
  if (!limit) return "365d";
  if (limit.limitType === "atSpecifiedTime") return `${Math.max(1, new Date(limit.maxDateAndTime).getTime() - Date.now())}ms`;
  const [amount, unit] = [Number(limit.resumeAmount ?? 1), UNITS[limit.resumeUnit ?? "hours"]];
  return Number.isInteger(amount) ? `${amount}${unit}` : `${Math.round(amount * { m: 60, h: 3600, d: 86400 }[unit])}s`;
};
/** A question's name in the form, from its words. */
const slug = (text, at) => (written(text).normalize("NFD").replace(/[^\w\s-]/g, "").trim().toLowerCase().replace(/[^a-z0-9]+/g, "_").replace(/^[_0-9]+/, "").slice(0, 40) || "field") + `_${at + 1}`;
/** The fields of n8n's form: the ones @blok/approvals asks, and how to read them back. */
const formOf = (fields) => {
  const [form, read] = [[], []];
  for (const [at, f] of fields.entries()) {
    const [name, label] = [slug(f.fieldLabel, at), written(f.fieldName || f.fieldLabel)];
    const words = (written(f.fieldLabel) || label || "Your answer").slice(0, 200);
    const options = (f.fieldOptions?.values ?? []).map((o) => written(o.option).slice(0, 200));
    if (f.fieldType === "hiddenField" || f.fieldType === "html") {
      if (f.fieldType === "hiddenField" || f.elementName) read.push([name, f.fieldName ?? f.elementName, "given", f.fieldValue ?? f.html]);
    } else if (f.fieldType === "checkbox" || f.multiselect) {
      // One box for each choice.
      const boxes = options.map((option, n) => [`${name}_${n + 1}`, option]);
      form.push(...boxes.map(([box, option]) => ({ name: box, label: `${words}: ${option}`.slice(0, 200), type: "checkbox" })));
      read.push([name, label, "list", boxes]);
    } else {
      const type = KINDS[f.fieldType] ?? "text";
      form.push({ name, label: words, type, ...(type === "select" ? { options } : {}), ...(f.requiredField ? { required: true } : {}) });
      read.push([name, label, f.fieldType === "number" ? "number" : f.fieldType === "radio" ? "one" : "text"]);
    }
  }
  return { form, read };
};
/** The question a "send and wait" step asks, once, of whoever it wrote to. */
export const question = ({ subject, message, kind, fields, to, channel, limit }, arrived) => {
  const text = channel === "email" ? plainText(message) : written(message);
  const [first, ...rest] = text.split("\n");
  const title = plainText(subject ?? "") || (first.length <= 300 ? first : "") || `${text.slice(0, 200)}...`;
  const { form, read } = kind === "form" ? formOf(json(fields, "The form's fields")) : {};
  const people = channel === "email" ? list(to) : [written(to).trim()];
  return {
    call: {
      title: title.slice(0, 300), details: (title === first ? rest.join("\n").trim() : text).slice(0, 10000) || undefined, kind, form,
      approvers: people.map((address) => ({ id: address, [channel]: address })), channels: [channel], expiresIn: openFor(limit),
    },
    keep: { arrived, read },
  };
};
/** What the person answered, as n8n gave it; without an answer in time, what arrived goes on. */
export const replied = ({ outcome, approved, at, answer }, { arrived, read }) => {
  if (outcome === "expired") return arrived;
  const lists = (read ?? []).filter(([, , kind]) => kind === "list").map(([name, , , boxes]) => [name, boxes.filter(([box]) => answer?.[box]).map(([, option]) => option)]);
  const said = read ? filled({ ...answer, ...Object.fromEntries(lists) }, read).json : outcome === "answered" ? { text: answer } : { approved };
  return { data: { ...said, respondedAt: at } };
};
