// Steps brought from n8n that wait for somebody: the later pages of a form, and a call that goes
// on with the run. What a run asks now is a row of the table n8n_pages: the step writes it, the
// app's routes /form-waiting/:page and /webhook-waiting/:page read it and send the answer to the run.
// Written by `blokctl import n8n`; it is yours to change.
import { createHash } from "node:crypto";
import { answer, each, ending, filled, plainText, written } from "../lib/items.mjs";

const fail = (code, message) => Object.assign(new Error(message), { code });

// ---------------------------------------------------------------- a page's questions

const TYPES = {
  pdf: ["application/pdf"], png: ["image/png"], jpg: ["image/jpeg"], jpeg: ["image/jpeg"], webp: ["image/webp"], gif: ["image/gif"],
  csv: ["text/csv", "application/vnd.ms-excel"], txt: ["text/plain"], json: ["application/json"], mp3: ["audio/mpeg"], mp4: ["video/mp4"],
  docx: ["application/vnd.openxmlformats-officedocument.wordprocessingml.document"], xlsx: ["application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"],
};
const text = { type: "string" };
/** A file as the host hands it over. A type nobody knows here lets every file in. */
const aFile = ({ acceptFileTypes }) => {
  const types = written(acceptFileTypes ?? "").split(",").map((end) => end.trim().replace(/^\./, "").toLowerCase()).filter(Boolean).map((end) => TYPES[end]);
  const known = types.length > 0 && types.every(Boolean);
  return {
    type: "object",
    required: ["filename", "contentType", "size", "base64"],
    properties: { filename: text, contentType: known ? { ...text, enum: types.flat() } : text, size: { type: "integer" }, base64: text },
  };
};
/** How a question is asked, and how its answer is read back: a schema and a kind of `filled`. */
const asking = (field, version) => {
  const { fieldType: type, fieldOptions: given } = field;
  const options = [given?.values ?? given ?? []].flat().map((one) => written(one?.option ?? one)).filter(Boolean);
  const list = (items) => ({ type: "array", items, ...(field.requiredField ? { minItems: 1 } : {}) });
  const one = { type: "string", enum: [...new Set(options)] };
  if (["dropdown", "radio", "checkbox"].includes(type)) {
    if (!options.length) return ["text", text];
    if (type === "checkbox" || (type === "dropdown" && field.multiselect && version < 2.3)) return ["list", list(one)];
    return [type === "radio" ? "one" : "text", one];
  }
  if (type === "textarea") return ["text", { ...text, maxLength: 20000 }];
  if (type === "number") return ["number", { type: "number" }];
  if (["email", "date", "password"].includes(type)) return ["text", { ...text, format: type }];
  if (type === "file") return field.multipleFiles === false ? ["file", aFile(field)] : ["files", list(aFile(field))];
  return ["text", { ...text, ...(field.defaultValue ? { default: written(field.defaultValue) } : {}) }];
};
/** A text of n8n's page: BLOK's shows no HTML, so a link keeps its address in words. */
const shown = (html) => plainText(written(html ?? "").replace(/<a\s[^>]*?href=["']([^"']+)["'][^>]*>([\s\S]*?)<\/a>/gi, (_, to, words) => `${words} (${to})`));

/** The form of a page and what reads its answers back, from n8n's fields. */
function pageOf({ title, intro, submit, fields, version }) {
  const [words, properties, required, read] = [[], {}, [], []];
  const said = [shown(intro)];
  const list = typeof fields === "string" ? JSON.parse(fields) : (fields ?? []);
  for (const [at, field] of list.entries()) {
    const type = field.fieldType;
    const label = written(field.fieldName || (type === "html" ? field.elementName : field.fieldLabel) || "");
    if (type === "html" || type === "hiddenField") {
      if (type === "html") said.push(shown(field.html));
      if (label) read.push([`field_${at}`, label, "given", type === "html" ? field.html : field.fieldValue]);
      continue;
    }
    const name = `field_${at}`;
    const [kind, schema] = asking(field, version);
    properties[name] = schema;
    if (field.requiredField) required.push(name);
    const asked = shown(field.fieldLabel || label) || `Question ${at + 1}`;
    words.push({ name, label: asked, ...(field.placeholder ? { help: written(field.placeholder) } : {}) });
    read.push([name, label, kind]);
  }
  if (!words.length) {
    // n8n's page has its button alone; this one asks for a tick nobody has to give.
    properties.seen = { type: "boolean" };
    words.push({ name: "seen", label: "OK" });
  }
  const about = said.filter(Boolean).join("\n\n");
  const form = { title: shown(title) || "Form", ...(about ? { intro: about } : {}), ...(submit ? { submit: shown(submit) } : {}), fields: words };
  return { page: { form, body: { type: "object", properties, required } }, read };
}

// ---------------------------------------------------------------- what a run waits for

const UNITS = { seconds: 1, minutes: 60, hours: 3600, days: 86400 };
/** How long it waits: what the step says, or a year. */
const timeout = (limit, now) => {
  if (!limit) return "365d";
  const seconds = limit.until ? (new Date(limit.until).getTime() - now) / 1000 : Number(limit.amount) * (UNITS[limit.unit] ?? 3600);
  if (!Number.isFinite(seconds)) throw fail("expression_failed", "The time to wait could not be read.");
  return `${Math.max(1, Math.ceil(seconds))}s`;
};
const save = (ctx, address, { event, page, hook = null, then = { wait: true }, end = null }) => ctx.sql(
  `INSERT INTO n8n_pages (address, run, event, page, hook, next, answer, at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
   ON CONFLICT (address) DO UPDATE SET event = excluded.event, page = excluded.page, hook = excluded.hook, next = excluded.next, answer = excluded.answer, at = excluded.at
   WHERE n8n_pages.event <> excluded.event`,
  [address, ctx.runId ?? "", event, JSON.stringify(page), hook, JSON.stringify(then), end && JSON.stringify(end), ctx.now],
);
/** A name that no other wait of the run has, and the same one when the step runs again. */
const eventOf = (ctx) => `n8n-${createHash("sha256").update(ctx.stepKey ?? "").digest("hex").slice(0, 20)}`;

/** Leaves what the run asks for the app's route, and says what to wait for. */
export const asked = (options, make) => async (input, ctx) => {
  const [first] = await each({ ...options, once: true }, input, ctx, make);
  if (!first) return { event: null, timeout: null, read: [], from: {}, limited: false };
  const { limit, hook, after, ...own } = first.given;
  const { page, read } = hook ? { page: { said: AFTER }, read: [] } : pageOf(own);
  const event = eventOf(ctx);
  await save(ctx, input.address, { event, page, hook, ...(after ? { then: { said: { ...AFTER, ...after } } } : {}) });
  return { event, timeout: timeout(limit, ctx.now), read, from: first.from, limited: Boolean(limit) };
};
const AFTER = { title: "Form Submitted", text: "Your response has been recorded" };

/** What came: one item with the answers, or the items that arrived when nobody answered in time. */
export const heard = (options) => async (input) => {
  const { event, read, from, limited } = input.asked;
  if (event === null) return ending(options, []);
  const { payload, timedOut } = input.said;
  if (timedOut) {
    if (!limited) throw fail("stopped", `Nobody answered "${options.name}" in a year.`);
    return ending(options, (input.items ?? []).flatMap((list) => list ?? []));
  }
  if (options.hook) return ending(options, [{ json: payload, from }]);
  const made = filled(payload, read);
  return ending(options, [{ ...made, json: { ...made.json, submittedAt: new Date().toISOString(), formMode: "production" }, from }]);
};

/** The end of a form of several pages: the last one says it, or sends the person elsewhere. */
export const closing = (how) => async (input, ctx) => {
  const { answer: end } = await answer(how)(input, ctx);
  const event = eventOf(ctx);
  // The endings of other runs, some with a file, are looked at within two days.
  await ctx.sql("DELETE FROM n8n_pages WHERE answer IS NOT NULL AND at < $1", [ctx.now - 172_800_000]);
  if (end.body && (end.status ?? 200) === 200) await save(ctx, input.address, { event, page: { said: end.body } });
  else await save(ctx, input.address, { event, page: { goTo: `/form-ended/${input.address}` }, end });
  return {};
};

// ---------------------------------------------------------------- the routes

const row = async (ctx, address) => (await ctx.sql("SELECT run, event, page, hook, answer FROM n8n_pages WHERE address = $1", [address])).rows[0];
/** What the page of a run shows now (`form.from`). A run that asked nothing yet may still do it. */
export const page = async ({ params }, ctx) => {
  const found = await row(ctx, params.page);
  if (found?.hook) throw fail("not_found", "There is no form at this address.");
  return found ? JSON.parse(found.page) : { wait: true };
};
/** What a run waits for: `hook` is the method and the suffix of a call, and nothing for a form. */
export const waiting = async ({ page: address, method, path = "" }, ctx) => {
  const found = await row(ctx, address);
  const suffix = path.split("/")[3];
  const hook = method ? [method, suffix].filter(Boolean).join(" ") : null;
  if (!found || (found.hook ?? null) !== hook) throw fail("not_found", "No run waits for this call.");
  if (method && !JSON.parse(found.page).said) throw fail("conflict", "The run went on already.");
  return { event: found.event, run: found.run };
};
/** The answer a form ended with. */
export const ended = async ({ page: address }, ctx) => {
  const found = await row(ctx, address);
  if (!found?.answer) throw fail("not_found", "There is nothing at this address any more.");
  return { answer: JSON.parse(found.answer) };
};
