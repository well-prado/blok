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
    : Object.fromEntries((p.fieldsUi?.fieldValues ?? []).map((f) => [f.fieldId ?? f.fieldName, f.fieldValue]));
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
  const said = (m) => (m.parts ? { role: "user", content: m.parts } : { role: m.role ?? "user", content: written(m.content ?? m.message) });
  const all = messages.filter((m) => m && (m.parts ? m.parts.length > 0 : written(m.content ?? m.message) !== "")).map(said);
  const system = all.filter((m) => m.role === "system").map((m) => m.content).join("\n\n");
  const rest = all.filter((m) => m.role !== "system");
  return rest.length ? { ...(system ? { system } : {}), messages: rest } : { messages: [{ role: "user", content: system }] };
};
/** An image for a model to look at, as its provider writes it: a file of the item, or an address. */
export const image = (provider, given, detail) => {
  const at = typeof given === "string";
  if (provider === "gemini") return at ? { fileData: { fileUri: given } } : { inlineData: { mimeType: given.mimeType, data: given.data } };
  if (provider === "anthropic") return { type: "image", source: at ? { type: "url", url: given } : { type: "base64", media_type: given.mimeType, data: given.data } };
  return { type: "image_url", image_url: present({ url: at ? given : `data:${given.mimeType};base64,${given.data}`, detail: detail === "auto" ? undefined : detail }) };
};
/** Every image the item carries. */
export const images = (provider, files) => Object.values(files ?? {}).filter((f) => f.mimeType?.startsWith("image/")).map((f) => image(provider, f));
/** The items of a list a model wrote as one text; fewer than were asked for is a wrong answer. */
export const itemsOf = (said, separator, count) => {
  const all = said.split(separator).map((one) => one.trim()).filter(Boolean);
  if (count > 0 && all.length < count) throw Object.assign(new Error(`The model gave ${all.length} items in the place of ${count}.`), { code: "call_failed" });
  return all.map((text) => ({ text }));
};
/** What asks a model for such a list. */
export const asList = (separator, count) => `Answer only with a list${count > 0 ? ` of ${count} items` : ""}, with ${JSON.stringify(separator)} between one item and the next.`;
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

// Addresses.
/** A value inside an address's path. */
export const segment = (v) => {
  const said = written(v).trim();
  if (!said) throw Object.assign(new Error("A part of the address is empty."), { code: "expression_failed" });
  return encodeURIComponent(said);
};
/** An address with its query: a list repeats its name, and an empty value is left out. */
export const address = (base, query) => {
  const given = Object.entries(present(query)).flatMap(([name, v]) => (Array.isArray(v) ? v : [v]).map((one) => [name, written(one)]));
  return given.length ? `${base}?${new URLSearchParams(given)}` : base;
};

// Google.
const daysAgo = { today: ["today", "today"], yesterday: ["yesterday", "yesterday"], last30days: ["30daysAgo", "today"] };
/** A Google Analytics report, from the metrics and dimensions picked. */
export const report = (p, zone) => {
  const day = (v) => (/^\d{4}-\d\d-\d\d$/.test(v) ? v : new Intl.DateTimeFormat("en-CA", { timeZone: zone }).format(instant(v)));
  const [startDate, endDate] = p.dateRange === "custom" ? [day(p.startDate), day(p.endDate)] : (daysAgo[p.dateRange] ?? ["7daysAgo", "today"]);
  const names = (picked, usual) => (picked ?? [{}]).map((one) => ({ name: one.listName === "other" ? one.name : (one.listName ?? usual) }));
  return present({
    dateRanges: [{ startDate, endDate }], metrics: names(p.metricsGA4?.metricValues, "totalUsers"), dimensions: names(p.dimensionsGA4?.dimensionValues, "date"),
    limit: p.returnAll ? 100000 : (p.limit ?? 50), ...p.additionalFields,
  });
};
/** A report's rows, each an object by the names of its columns. */
export const reported = ({ dimensionHeaders = [], metricHeaders = [], rows = [] }) =>
  rows.map((r) => Object.fromEntries([...dimensionHeaders.map((h, at) => [h.name, r.dimensionValues[at].value]), ...metricHeaders.map((h, at) => [h.name, r.metricValues[at].value])]));
/** A task of Google Tasks. */
export const task = ({ dueDate, ...given } = {}) => present({ ...given, due: dueDate && instant(dueDate).toISOString() });
/** A person of Google Contacts: as it comes, or the short form n8n made. */
export const person = (one, raw) => {
  const contactId = one.resourceName?.split("/")[1];
  if (raw) return { contactId, ...one };
  const { metadata: _, ...names } = one.names?.[0] ?? {};
  const byType = (all) => all && all.reduce((made, { type = "other", value }) => ({ ...made, [type]: [...(made[type] ?? []), value] }), {});
  return { contactId, ...one, ...(one.names ? { names } : {}), ...present({ emailAddresses: byType(one.emailAddresses), phoneNumbers: byType(one.phoneNumbers) }) };
};
const ABOUT = "addresses,biographies,birthdays,emailAddresses,events,names,nicknames,occupations,organizations,phoneNumbers,photos,relations,urls,userDefined";
/** Which people, and what of each. */
export const people = (p) => {
  const asked = list(p.fields).join(",");
  const mask = !asked || asked.includes("*") ? ABOUT : asked;
  const pageSize = p.returnAll ? (p.useQuery ? 30 : 100) : (p.limit ?? 100);
  return p.useQuery ? { query: written(p.query), readMask: mask, pageSize: Math.min(30, pageSize) } : { personFields: mask, pageSize };
};
/** The texts to change in a presentation. */
export const slides = (p) => ({
  requests: (p.textUi?.textValues ?? []).map((t) => ({ replaceAllText: { replaceText: written(t.replaceText), pageObjectIds: t.pageObjectIds ?? [], containsText: { text: t.text, matchCase: t.matchCase ?? false } } })),
  ...(p.options?.revisionId ? { writeControl: { requiredRevisionId: p.options.revisionId } } : {}),
});
/** Whether a calendar is free, or the times it is not. */
export const free = (out, as) => {
  const busy = out.calendars[0]?.busy ?? [];
  if (as === "bookedSlots") return busy;
  if (as === "raw") return { kind: "calendar#freeBusy", timeMin: out.timeMin, timeMax: out.timeMax, calendars: Object.fromEntries(out.calendars.map((c) => [c.id, { busy: c.busy }])) };
  return { available: busy.length === 0 };
};
/** A message of Gmail with its headers as fields. */
export const mailed = ({ payload = {}, labelIds, ...message }) => {
  const { headers = [], ...rest } = payload;
  return { ...message, payload: rest, labels: (labelIds ?? []).map((id) => ({ id, name: id })), ...Object.fromEntries(headers.map((h) => [h.name, h.value])) };
};
/** What to look for in Gmail, in its own words. */
export const mailsFrom = (f = {}) => {
  const seconds = (v) => Math.floor(instant(v).getTime() / 1000);
  return [f.q, f.sender && `from:${f.sender}`, ["read", "unread"].includes(f.readStatus) && `is:${f.readStatus}`, f.receivedAfter && `after:${seconds(f.receivedAfter)}`, f.receivedBefore && `before:${seconds(f.receivedBefore)}`]
    .filter(Boolean).join(" ");
};

/** An event of a calendar, by Google's own names. */
export const appointment = (e) => {
  const at = (day) => (e.allDay ? { date: day } : { dateTime: day });
  const { start, end, url, meetUrl, attendees, allDay, ...rest } = e ?? {};
  const people = attendees?.map((a) => ({ email: a.email, responseStatus: a.response }));
  return present({ ...rest, htmlLink: url, hangoutLink: meetUrl, start: start && at(start), end: end && at(end), attendees: people?.length ? people : undefined });
};

// What a service says when something happened.
/** The answers of a Typeform by their questions, alone or inside the whole call. */
export const formSaid = (body, simple, alone) => {
  const said = body?.form_response ?? {};
  if (!simple && !alone) return body ?? {};
  const asked = Object.fromEntries((said.definition?.fields ?? []).map((f) => [f.id, f.title.replaceAll("{{", "[").replaceAll("}}", "]")]));
  const plain = (a) => { const v = a[a.type]; return a.type === "choice" ? v?.label ?? v?.other : a.type === "choices" ? [...(v?.labels ?? []), ...(v?.other ? [v.other] : [])] : v; };
  const answers = Object.fromEntries((said.answers ?? []).map((a) => (simple ? [asked[a.field.id] ?? a.field.ref, plain(a)] : [a.field.id, a])));
  return alone ? answers : { ...body, form_response: { ...said, answers } };
};
/** HubSpot's list of what happened, of the kinds asked for: `[name, property?]`. */
export const happened = (body, kinds) => (Array.isArray(body) ? body : [body ?? {}])
  .filter((e) => !kinds.length || kinds.some(([name, property]) => name === e.subscriptionType && (!property || property === e.propertyName)))
  .map(({ objectId, ...e }) => ({ ...e, [`${String(e.subscriptionType).split(".")[0]}Id`]: objectId }));
/** The answers of a Jotform, by the texts of its questions when they came with it. */
export const submitted = (body, alone, questions) => {
  const { rawRequest, ...rest } = body ?? {};
  const all = Object.entries(rawRequest ? JSON.parse(rawRequest) : {});
  const text = (name) => questions[/^q(\d+)_/.exec(name)?.[1]]?.text;
  const answers = Object.fromEntries(questions ? all.filter(([k]) => text(k)).map(([k, v]) => [text(k), v]) : all);
  return alone ? answers : { ...rest, rawRequest: answers };
};

// LinkedIn.
/** Who writes a post. */
export const writer = (p) => (p.postAs === "organization" ? `urn:li:organization:${p.organization}` : `urn:li:person:${p.person}`);
/** A post's text as LinkedIn reads it: the signs it gives a meaning to are escaped. */
export const littleText = (text) => written(text).replace(/[\\|{}@[\]()<>*_~]/g, "\\$&");
/** A post with an image, for LinkedIn's Posts API. */
export const posted = ({ image, title, ...post }) => ({
  ...post, distribution: { feedDistribution: "MAIN_FEED", targetEntities: [], thirdPartyDistributionChannels: [] },
  content: { media: present({ id: image, title }) }, lifecycleState: "PUBLISHED", isReshareDisabledByAuthor: false,
});

// Microsoft.
const SHORT = "id,conversationId,subject,bodyPreview,from,toRecipients,categories,hasAttachments";
/** Which messages of Outlook, and what of each. */
export const outlook = (p, one) => {
  const output = p.output ?? "simple";
  const $select = output === "simple" ? SHORT : output === "fields" ? list(p.fields).join(",") : undefined;
  if (one) return present({ $select });
  const { search, filterBy, filters: f = {} } = p.filtersUI?.values ?? {};
  const said = (v) => `'${written(v).replaceAll("'", "''")}'`;
  const folders = list(f.foldersToInclude).map((id) => `parentFolderId eq ${said(id)}`);
  const all = [
    folders.length && `(${folders.join(" or ")})`,
    f.sender && `(from/emailAddress/address eq ${said(f.sender)} or from/emailAddress/name eq ${said(f.sender)})`,
    typeof f.hasAttachments === "boolean" && `hasAttachments eq ${f.hasAttachments}`,
    ["read", "unread"].includes(f.readStatus) && `isRead eq ${f.readStatus === "read"}`,
    f.receivedAfter && `receivedDateTime ge ${instant(f.receivedAfter).toISOString()}`,
    f.receivedBefore && `receivedDateTime le ${instant(f.receivedBefore).toISOString()}`,
    f.custom,
  ].filter(Boolean);
  const looked = filterBy === "search" ? { $search: `"${written(search).replaceAll('"', "")}"` } : { $filter: all.join(" and ") };
  return present({ $select, ...looked, $top: p.returnAll || (looked.$search && !p.limit) ? 100 : (p.limit ?? 50) });
};
/** A message of Outlook in n8n's short form. */
export const shortMail = (m) => ({
  id: m.id, conversationId: m.conversationId, subject: m.subject, bodyPreview: m.bodyPreview, from: m.from?.emailAddress?.address,
  to: (m.toRecipients ?? []).map((to) => to.emailAddress.address), categories: m.categories, hasAttachments: m.hasAttachments,
});
/** A message for Outlook to send, or to keep as a draft. */
export const outgoing = (p, binary) => {
  const more = p.additionalFields ?? {};
  const to = (v) => { const all = list(v).map((address) => ({ emailAddress: { address } })); return all.length ? all : undefined; };
  const files = attachments((more.attachments?.attachments ?? []).map((a) => a.binaryPropertyName), binary);
  return present({
    subject: written(p.subject), body: { content: written(p.bodyContent), contentType: more.bodyContentType ?? "text" },
    toRecipients: to(p.toRecipients ?? more.toRecipients), ccRecipients: to(more.ccRecipients), bccRecipients: to(more.bccRecipients), replyTo: to(more.replyTo),
    importance: more.importance, categories: more.categories && list(more.categories),
    attachments: files?.map((f) => ({ "@odata.type": "#microsoft.graph.fileAttachment", name: f.filename, contentBytes: f.contentBase64, contentType: f.contentType })),
  });
};
/** An answer to a message of Outlook: only a comment above what was written before, or a whole text of its own. */
export const answering = (p, binary) => {
  const { subject, body, ...more } = outgoing({ bodyContent: p.message, subject: p.additionalFields?.subject, additionalFields: p.additionalFields }, binary);
  if (!p.additionalFields?.bodyContentType && !subject) return present({ comment: written(p.message), message: Object.keys(more).length ? more : undefined });
  return { message: present({ body, subject: subject || undefined, ...more }) };
};
/** The rows of a sheet as objects, by the names in its first one. */
export const sheetRows = ([names = [], ...rows]) => rows.map((r) => Object.fromEntries(names.map((name, at) => [name, r[at]])));

// Shops, customers, code.
/** Shopify's number inside `gid://shopify/Order/123`. */
export const shopId = (id) => Number(written(id).split("/").at(-1));
/** HubSpot's conditions as the ones of one group. */
export const sought = (ui) => {
  const groups = (ui?.filterGroupsValues ?? []).map((g) => g.filtersUi?.filterValues ?? []).filter((g) => g.length);
  if (groups.length > 1) throw Object.assign(new Error("HubSpot's search has several groups of conditions, any of which may hold: make one step for each group."), { code: "not_translated" });
  return groups[0]?.map((f) => present({ property: written(f.propertyName).split("|")[0], operator: f.operator ?? "EQ", value: f.value === undefined ? undefined : written(f.value), highValue: f.highValue === undefined ? undefined : written(f.highValue) }));
};
const COMPANY = {
  companyDomainName: "domain", countryRegion: "country", stateRegion: "state", streetAddress: "address", postalCode: "zip", phoneNumber: "phone", websiteUrl: "website",
  numberOfEmployees: "numberofemployees", annualRevenue: "annualrevenue", twitterHandle: "twitterhandle", twitterBio: "twitterbio", yearFounded: "founded_year", aboutUs: "about_us",
  linkedInCompanyPage: "linkedin_company_page", facebookCompanyPage: "facebook_company_page", isPublic: "is_public", lifecycleStatus: "lifecyclestage", leadStatus: "hs_lead_status", companyOwner: "hubspot_owner_id",
};
/** A company's fields as HubSpot names its properties. */
export const company = ({ customPropertiesUi, ...given } = {}) => {
  const own = (customPropertiesUi?.customPropertiesValues ?? []).map((c) => [written(c.property).split("|")[0], written(c.value)]);
  return Object.fromEntries([...Object.entries(present(given)).map(([name, v]) => [COMPANY[name] ?? name, written(v)]), ...own]);
};
const ACTIVITY = {
  meeting: ["meetings", { title: "hs_meeting_title", body: "hs_meeting_body" }], task: ["tasks", { subject: "hs_task_subject", body: "hs_task_body", status: "hs_task_status" }],
  call: ["calls", { title: "hs_call_title", body: "hs_call_body", status: "hs_call_status" }], email: ["emails", { subject: "hs_email_subject", html: "hs_email_html", text: "hs_email_text" }],
};
/** Something done with a customer of HubSpot, and who it was with. */
export const activity = (p) => {
  const [objectType, names] = ACTIVITY[p.type];
  const said = Object.entries(present(p.metadata ?? {})).filter(([name]) => names[name]).map(([name, v]) => [names[name], written(v)]);
  const { contactIds, companyIds, dealIds } = p.additionalFields?.associations ?? {};
  const linkTo = Object.entries({ contacts: contactIds, companies: companyIds, deals: dealIds }).flatMap(([type, ids]) => list(ids).map((id) => ({ objectType: type, objectId: written(id) })));
  return present({ objectType, properties: { hs_timestamp: written(p.metadata?.startTime ?? new Date().toISOString()), ...Object.fromEntries(said) }, linkTo: linkTo.length ? linkTo : undefined });
};
/** An issue or pull request with GitHub's own names. */
export const issue = ({ author, url, createdAt, updatedAt, closedAt, labels = [], assignees = [], ...given }) => ({
  ...given, html_url: url, user: { login: author }, labels: labels.map((name) => ({ name })), assignees: assignees.map((login) => ({ login })), created_at: createdAt, updated_at: updatedAt, closed_at: closedAt,
});

// Models and data.
/** Files for Gemini to look at: by address, or of the item. */
export const inline = (p, urls, binary) =>
  p.inputType === "binary"
    ? list(p.binaryPropertyName || "data").map((name) => ({ inlineData: { mimeType: file(binary, name).mimeType, data: file(binary, name).data } }))
    : list(urls).map((fileUri) => ({ fileData: { fileUri } }));
/** The images a model of Google made, as `{ data, mimeType }`. */
export const drawn = (body) => {
  const made = body.predictions
    ? body.predictions.map((one) => ({ data: one.bytesBase64Encoded, mimeType: one.mimeType ?? "image/png" }))
    : (body.candidates?.[0]?.content?.parts ?? []).flatMap((part) => (part.inlineData ? [part.inlineData] : []));
  if (!made.length) throw Object.assign(new Error("The model answered with no image."), { code: "call_failed" });
  return made;
};
/** MongoDB's own ids, `{ $oid }`, as text. */
export const plainIds = (v) => {
  if (Array.isArray(v)) return v.map(plainIds);
  if (v === null || typeof v !== "object") return v;
  if (typeof v.$oid === "string") return v.$oid;
  if ("$date" in v) return typeof v.$date === "string" ? v.$date : new Date(Number(v.$date?.$numberLong ?? v.$date)).toISOString();
  return Object.fromEntries(Object.entries(v).map(([k, one]) => [k, plainIds(one)]));
};
/** The fields of the item that a MongoDB step names, with its dates as dates. */
export const chosen = (p, item) => {
  const days = list(p.options?.dateFields);
  return Object.fromEntries(list(p.fields).map((name) => [name, days.includes(name) && item[name] ? { $date: instant(item[name]).toISOString() } : item[name] ?? null]));
};
/** What finds a document: its own id is not a text there. */
export const byId = (name, item) => (name === "_id" && /^[0-9a-f]{24}$/i.test(written(item[name])) ? { $oid: item[name] } : item[name]);
/** A text as one word of a shell's command. */
export const quoted = (v) => `'${written(v).replaceAll("'", "'\\''")}'`;
/** An Actor's run: when the step waits for its end, only one that ended goes on. */
export const ran = (run, waits) => {
  if (waits && ["READY", "RUNNING"].includes(run.status)) throw Object.assign(new Error(`The Actor's run ${run.id} is still working after a minute: wait for it with apify/get-run@1.`), { code: "call_failed" });
  return run;
};
/** The width and height a PNG, JPEG, GIF or WebP says it has. */
const measured = (base64) => {
  const x = Buffer.from(base64, "base64");
  if (x[0] === 0x89) return { width: x.readUInt32BE(16), height: x.readUInt32BE(20) };
  if (x.toString("latin1", 0, 3) === "GIF") return { width: x.readUInt16LE(6), height: x.readUInt16LE(8) };
  if (x.toString("latin1", 8, 12) === "WEBP") {
    const kind = x.toString("latin1", 12, 16);
    if (kind === "VP8X") return { width: x.readUIntLE(24, 3) + 1, height: x.readUIntLE(27, 3) + 1 };
    if (kind === "VP8 ") return { width: x.readUInt16LE(26) & 0x3fff, height: x.readUInt16LE(28) & 0x3fff };
    const bits = x.readUInt32LE(21);
    return { width: (bits & 0x3fff) + 1, height: ((bits >> 14) & 0x3fff) + 1 };
  }
  // A JPEG says its size in its first frame header (SOF), after segments of any kind.
  for (let at = 2; at + 9 < x.length && x[at] === 0xff; at += 2 + x.readUInt16BE(at + 2)) {
    if (x[at + 1] >= 0xc0 && x[at + 1] <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(x[at + 1])) return { width: x.readUInt16BE(at + 7), height: x.readUInt16BE(at + 5) };
  }
  throw Object.assign(new Error("The size of this image could not be read."), { code: "call_failed" });
};
/** The size to give an image, by n8n's ways of keeping its shape: "maximumArea" is so many pixels in all. */
export const resized = (p, image) => {
  const width = Math.round(Number(p.width ?? 500));
  const height = Math.round(Number(p.height ?? 500));
  const way = p.resizeOption ?? "maximumArea";
  const exact = (w, h) => ({ width: Math.max(1, Math.floor(w)), height: Math.max(1, Math.floor(h)), fit: "fill", withoutEnlargement: false });
  if (way === "ignoreAspectRatio") return exact(width, height);
  if (way === "onlyIfLarger") return { width, height, fit: "inside", withoutEnlargement: true };
  const now = measured(image);
  if (way === "percent") return exact((now.width * width) / 100, (now.height * height) / 100);
  if (way === "maximumArea") {
    const by = Math.sqrt((width * height) / (now.width * now.height));
    return exact(now.width * by, now.height * by);
  }
  if (way === "onlyIfSmaller" && (now.width >= width || now.height >= height)) return exact(now.width, now.height);
  return { width, height, fit: way === "minimumArea" ? "outside" : "inside", withoutEnlargement: false };
};

// Salesforce, whose fields are its own names: `firstName` is FirstName there.
const SALESFORCE = { owner: "OwnerId", lastname: "LastName", firstname: "FirstName", acconuntId: "AccountId" };
/** A record's fields, with those of the customer's own (`custom` when all of them are). */
export const record = ({ customFieldsUi, ...given }, custom = false) => {
  const named = (k) => (custom ? k : (SALESFORCE[k] ?? k[0].toUpperCase() + k.slice(1)));
  const own = (customFieldsUi?.customFieldsValues ?? []).map((f) => [f.fieldId, f.value]);
  return Object.fromEntries([...Object.entries(given).map(([k, v]) => [named(k), v]), ...own].filter(([, v]) => v !== undefined));
};
const inSoql = (v) => {
  if (typeof v === "number" || typeof v === "boolean" || v === null) return String(v);
  // Dates, numbers and true or false go bare.
  if (/^(-?\d+(\.\d+)?|true|false|null|\d{4}-\d\d-\d\d(T[\d:.]+(Z|[+-]\d\d:?\d\d))?)$/.test(written(v))) return written(v);
  return `'${written(v).replaceAll("\\", "\\\\").replaceAll("'", "\\'")}'`;
};
/** The query of a list of records: its fields, conditions and limit. */
export const soql = (object, p) => {
  const names = list(p.options?.fields);
  for (const name of names) if (!/^[A-Za-z][\w.]*$/.test(name)) throw Object.assign(new Error(`"${name}" is not the name of a field.`), { code: "expression_failed" });
  const signs = { equal: "=" };
  const where = (p.options?.conditionsUi?.conditionValues ?? []).map((c) => `${c.field} ${signs[c.operation] ?? c.operation ?? "="} ${inSoql(c.value)}`);
  const fields = names.length ? names : object === "Task" ? ["Id", "Subject", "Status"] : object === "Case" ? ["Id", "CaseNumber", "Status"] : ["Id", "Name"];
  return `SELECT ${fields.join(", ")} FROM ${object}${where.length ? ` WHERE ${where.join(" AND ")}` : ""}${p.returnAll ? "" : ` LIMIT ${Number(p.limit ?? 50)}`}`;
};

// Pipedrive.
/** The fields of the customer's own, by their keys. */
export const customs = (ui) => (ui?.property?.length ? Object.fromEntries(ui.property.map((one) => [one.name, one.value])) : undefined);
export const contacts = (given) => given && list(given).map((value, at) => ({ value, primary: at === 0 }));
export const deal = (d) => ({
  id: d.dealId, title: d.title, status: d.status, value: d.value, currency: d.currency, person_id: d.personId, org_id: d.orgId,
  pipeline_id: d.pipelineId, stage_id: d.stageId, user_id: d.ownerId, add_time: d.addTime, update_time: d.updateTime, ...d.customFields,
});

/** A number that may not be there: an id of another record. */
export const integer = (v) => (v === undefined || v === null || v === "" ? undefined : Number(v));
/** `[{ name, value }]` as an object. */
export const pairs = (given) => Object.fromEntries((given ?? []).map((one) => [one.name, written(one.value)]));
/** Who an e-mail comes from, by name. */
export const sender = (email, name) => (name ? `${name} <${written(email)}>` : written(email));
/** A file as an address that holds it. */
export const dataUrl = (f) => `data:${f.mimeType ?? "application/octet-stream"};base64,${f.data}`;

/** What a TwiML that only speaks says, and how. */
export const spokenIn = (twiml) => {
  const text = written(twiml);
  const said = [...text.matchAll(/<Say([^>]*)>([\s\S]*?)<\/Say>/g)];
  const other = text.replace(/<\?[\s\S]*?\?>|<\/?Response>|<Say[^>]*>[\s\S]*?<\/Say>/g, "").trim();
  if (said.length !== 1 || other) throw Object.assign(new Error("This call does more than say one text: keep its TwiML at an address and give it as twimlUrl."), { code: "expression_failed" });
  const [, how, what] = said[0];
  const plain = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'" };
  const told = (name) => how.match(new RegExp(`${name}="([^"]*)"`))?.[1];
  return { say: what.trim().replace(/&(amp|lt|gt|quot|apos);/g, (_, c) => plain[c]), voice: told("voice"), language: told("language") };
};

const column = (n) => (n < 26 ? "" : column(Math.floor(n / 26) - 1)) + String.fromCharCode(65 + (n % 26));
/** The rows to write under a sheet's last one, in the order of its first. */
export const beneath = ({ values = [[]], rowIndex = 0, columnIndex = 0 }, { at, row }) => {
  const names = values[0].map(written);
  const empty = names.every((name) => !name);
  const rows = Array.isArray(row) ? row : [names.map((name) => row[name] ?? null)];
  if (empty && !Array.isArray(row)) throw Object.assign(new Error("The sheet has no names in its first row."), { code: "expression_failed" });
  const first = rowIndex + (empty ? 0 : values.length) + 1;
  const wide = Math.max(...rows.map((r) => r.length));
  const range = `${column(columnIndex)}${first}:${column(columnIndex + wide - 1)}${first + rows.length - 1}`;
  return { method: "PATCH", url: `${at}/range(address='${range}')`, body: { values: rows } };
};
