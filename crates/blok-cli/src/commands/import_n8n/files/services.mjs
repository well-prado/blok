// What the steps that call a service need to turn n8n's own fields into a Node's input.
// Written by `blokctl import n8n`; it is yours to change.
import { json, list, typed, written } from "../lib/items.mjs";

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
