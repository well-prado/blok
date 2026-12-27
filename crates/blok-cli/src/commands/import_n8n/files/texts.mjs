// Texts of other shapes, for the steps brought from n8n: HTML as Markdown or as a table, XML read and
// written, and dates in its old way of writing them.
// Written by `blokctl import n8n`; it is yours to change.
const fail = (message) => Object.assign(new Error(message), { code: "expression_failed" });
const isObject = (v) => v !== null && typeof v === "object" && !Array.isArray(v);

// ---------------------------------------------------------------- tags

// The names HTML gives to the characters from 160 to 255, in their order.
const LATIN = "nbsp iexcl cent pound curren yen brvbar sect uml copy ordf laquo not shy reg macr deg plusmn sup2 sup3 acute micro para middot cedil sup1 ordm raquo frac14 frac12 frac34 iquest Agrave Aacute Acirc Atilde Auml Aring AElig Ccedil Egrave Eacute Ecirc Euml Igrave Iacute Icirc Iuml ETH Ntilde Ograve Oacute Ocirc Otilde Ouml times Oslash Ugrave Uacute Ucirc Uuml Yacute THORN szlig agrave aacute acirc atilde auml aring aelig ccedil egrave eacute ecirc euml igrave iacute icirc iuml eth ntilde ograve oacute ocirc otilde ouml divide oslash ugrave uacute ucirc uuml yacute thorn yuml";
const NAMED = {
  ...Object.fromEntries(LATIN.split(" ").map((name, at) => [name, String.fromCharCode(160 + at)])),
  amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", ndash: "–", mdash: "—", lsquo: "‘", rsquo: "’", ldquo: "“", rdquo: "”",
  hellip: "…", bull: "•", euro: "€", trade: "™", rarr: "→", larr: "←", zwnj: "\u200c", zwj: "\u200d",
};
const point = (code) => (code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : "");
const decoded = (text) =>
  text.replace(/&(?:#x([0-9a-f]+)|#(\d+)|([a-z][a-z0-9]*));/gi, (as, hex, number, name) =>
    hex ? point(parseInt(hex, 16)) : number ? point(Number(number)) : (NAMED[name] ?? as));

const VOID = new Set("area base br col embed hr img input link meta source track wbr".split(" "));
/** What a tag ends when nobody closed the one before it: `<li>a<li>b`. */
const ENDS = { li: ["li"], p: ["p"], dt: ["dt", "dd"], dd: ["dt", "dd"], tr: ["tr", "td", "th"], td: ["td", "th"], th: ["td", "th"], option: ["option"] };
const INSIDE = new Set(["ul", "ol", "table", "dl", "select", "td", "th", "div", "blockquote"]);
const TAG = /<!--[\s\S]*?-->|<!\[CDATA\[([\s\S]*?)\]\]>|<![^>]*>|<\?[\s\S]*?\?>|<\/([^\s>]+)\s*>|<([a-z_][^\s/>]*)((?:\s+|"[^"]*"|'[^']*'|[^"'>])*?)(\/?)>/gi;

/** The tags of a text as a tree of `{ tag, attrs, inside }` and texts. */
const tree = (source, xml) => {
  const root = { tag: "", attrs: {}, inside: [] };
  const open = [root];
  const text = (value) => value && open.at(-1).inside.push(value);
  let at = 0;
  const wrong = (why) => {
    throw fail(`The XML does not read: ${why}`);
  };
  TAG.lastIndex = 0;
  for (let found = TAG.exec(source); found; found = TAG.exec(source)) {
    text(decoded(source.slice(at, found.index)));
    at = TAG.lastIndex;
    const [, cdata, end, start, rest, single] = found;
    if (cdata !== undefined) text(cdata);
    else if (end) {
      const name = xml ? end : end.toLowerCase();
      const from = open.findLastIndex((one) => one.tag === name);
      if (xml && from !== open.length - 1) wrong(`</${name}> closes nothing that is open`);
      if (from > 0) open.length = from;
    } else if (start) {
      const tag = xml ? start : start.toLowerCase();
      const attrs = {};
      for (const [, name, , a, b, c] of rest.matchAll(/([^\s=/]+)(\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s]+)))?/g)) {
        attrs[xml ? name : name.toLowerCase()] = decoded(a ?? b ?? c ?? "");
      }
      if (!xml && ENDS[tag]) {
        const from = open.findLastIndex((one) => ENDS[tag].includes(one.tag) || (INSIDE.has(one.tag) && !ENDS[tag].includes(one.tag)));
        if (from > 0 && ENDS[tag].includes(open[from].tag)) open.length = from;
      }
      const one = { tag, attrs, inside: [] };
      open.at(-1).inside.push(one);
      if (!xml && (tag === "script" || tag === "style")) {
        const end = source.slice(at).search(new RegExp(`</${tag}\\s*>`, "i"));
        TAG.lastIndex = at = end < 0 ? source.length : at + end;
      }
      if (!single && (xml || !VOID.has(tag))) open.push(one);
    }
  }
  text(decoded(source.slice(at)));
  if (xml && open.length > 1) wrong(`<${open.at(-1).tag}> has no end`);
  return root;
};

// ---------------------------------------------------------------- Markdown

const BLOCKS = new Set("address article aside blockquote body center dd details div dl dt fieldset figcaption figure footer form h1 h2 h3 h4 h5 h6 header hr html li main nav ol p pre section summary table ul".split(" "));
const GONE = new Set("head iframe noscript script style svg template title video audio canvas object select".split(" "));
const MARKS = { b: "**", strong: "**", i: "_", em: "_", s: "~~", del: "~~", strike: "~~" };
const plain = (node) => (typeof node === "string" ? node : node.inside.map(plain).join(""));
const escaped = (text) => text.replace(/[\\`*_~[\]]/g, "\\$&");
/** A line that starts like a list, a title or a quote without being one. */
const guarded = (text) => text.replace(/^(\s*)(\d+)\.(?=\s)/, "$1$2\\.").replace(/^(\s*)([-+#>]|#{2,6})(?=\s)/, "$1\\$2");

const table = (node, how) => {
  const rows = [];
  const look = (one) => {
    if (typeof one === "string") return;
    if (one.tag === "tr") rows.push(one.inside.filter((c) => c.tag === "td" || c.tag === "th").map((c) => inline(c.inside, { ...how, flat: true }).trim().replaceAll("|", "\\|").replace(/\s*\n\s*/g, " ")));
    else one.inside.forEach(look);
  };
  look(node);
  const count = Math.max(0, ...rows.map((r) => r.length));
  if (!count) return "";
  const wide = Array.from({ length: count }, (_, at) => Math.max(1, ...rows.map((r) => (r[at] ?? "").length)));
  const line = (cells) => `| ${wide.map((w, at) => (cells[at] ?? "").padEnd(w)).join(" | ")} |`;
  return [line(rows[0]), line(wide.map((w) => "-".repeat(w))), ...rows.slice(1).map(line)].join("\n");
};

const listed = (node, how) => {
  const items = node.inside.filter((one) => one.tag === "li");
  return items.map((item, at) => {
    const parts = blocks(item.inside, { ...how, depth: how.depth + 1 }).map((one) => (one.list ? one.text.split(/ {0,2}\n/).map((l) => `${"   ".repeat(how.depth)}${l}`).join("  \n") : one.text.trim()));
    return `${node.tag === "ol" ? `${at + 1}.` : "*"} ${parts.join("  \n")}`;
  }).join("\n");
};

const block = (node, how) => {
  const { tag, attrs, inside } = node;
  if (tag === "hr") return "---";
  if (/^h[1-6]$/.test(tag)) return `${"#".repeat(Number(tag[1]))} ${inline(inside, how).trim()}`;
  if (tag === "table") return table(node, how);
  if (tag === "li") return listed({ tag: "ul", inside: [node] }, how);
  if (tag === "ul" || tag === "ol") return listed(node, how);
  if (tag === "blockquote") return joined(blocks(inside, how)).trim().split("\n").map((l) => (l.startsWith(">") ? `>${l}` : `> ${l}`)).join("\n");
  if (tag === "pre") {
    const code = inside.find((one) => one.tag === "code");
    if (!code) return plain(node);
    const language = /(?:lang|language)-(\S+)/.exec(`${code.attrs.class ?? ""} ${attrs.class ?? ""}`)?.[1] ?? "";
    return `\`\`\`${language}\n${plain(node).replace(/\n$/, "")}\n\`\`\``;
  }
  return joined(blocks(inside, how));
};

const inline = (nodes, how) => {
  let out = "";
  for (const node of nodes) {
    if (typeof node === "string") {
      const text = escaped(node.replace(/\s+/g, " "));
      out += /(^|\s)$/.test(out) && out ? text.replace(/^ /, "") : text;
      continue;
    }
    const { tag, attrs, inside } = node;
    if (GONE.has(tag) || how.gone.has(tag)) continue;
    if (tag === "br") out = `${out.replace(/ $/, "")}  \n`;
    else if (tag === "img") out += attrs.src ? `![${attrs.alt ?? ""}](${attrs.src}${attrs.title ? ` "${attrs.title}"` : ""})` : "";
    else if (tag === "code") out += `\`${plain(node)}\``;
    else if (MARKS[tag]) {
      const [, before, text, after] = /^(\s*)([\s\S]*?)(\s*)$/.exec(inline(inside, how));
      const mark = MARKS[tag];
      if (text) out += `${before || (out.endsWith(mark) ? " " : "")}${mark}${text}${mark}${after}`;
    } else if (tag === "a" && attrs.href) {
      const text = inline(inside, { ...how, flat: true }).trim();
      if (plain(node).trim() === attrs.href) out += `<${attrs.href}>`;
      else if (text) out += `[${text}](${attrs.href}${attrs.title ? ` "${attrs.title}"` : ""})`;
    } else out += BLOCKS.has(tag) && !how.flat ? block(node, how) : inline(inside, how);
  }
  return out;
};

/** The blocks among some nodes: texts and marks side by side are one. */
const blocks = (nodes, how) => {
  const out = [];
  let run = [];
  const end = () => {
    const text = guarded(inline(run, how));
    if (text.trim()) out.push({ text });
    run = [];
  };
  for (const node of nodes) {
    if (typeof node !== "string" && (GONE.has(node.tag) || how.gone.has(node.tag))) continue;
    if (typeof node === "string" || !(BLOCKS.has(node.tag) || holds(node))) {
      run.push(node);
      continue;
    }
    end();
    const text = block(node, how);
    if (text.trim()) out.push({ text, list: node.tag === "ul" || node.tag === "ol" });
  }
  end();
  return out;
};
/** A mark or a link around whole blocks, as e-mails have them, is only what is inside it. */
const holds = (node) => typeof node !== "string" && !MARKS[node.tag] && node.tag !== "a" && node.inside.some((one) => BLOCKS.has(one.tag) || holds(one));
const joined = (all) => all.reduce((text, one, at) => (at ? `${text}${one.list && all[at - 1].list ? "\n" : "\n\n"}${one.text}` : one.text), "");

/** HTML as Markdown. `ignore` names tags to leave out, with commas. */
export const markdownOf = (html, ignore) => {
  if (typeof html !== "string") throw fail("There is no HTML to turn into Markdown.");
  const gone = new Set(String(ignore ?? "").split(",").map((t) => t.trim().toLowerCase()).filter(Boolean));
  return joined(blocks(tree(html).inside, { gone, depth: 1 }));
};

const upper = (name) => name.replace(/(^|\s)\S/g, (c) => c.toUpperCase());
/** The rows of a list as an HTML table. */
export const htmlTable = (rows, { capitalize, caption, table: tag, header, row, cell, styled = true } = {}) => {
  const style = { edge: "margin:0; padding:7px 20px 7px 0px; border-bottom:1px solid #eee" };
  const at = (css, more) => `${styled ? ` style='${css}'` : ""} ${more ?? ""}`;
  const names = [...new Set(rows.flatMap((r) => Object.keys(r)))];
  const shown = (v) => (typeof v === "boolean" ? `<input type="checkbox" ${v ? 'checked="checked"' : ""}/>` : String(v));
  const head = names.map((n) => `<th>${capitalize ? upper(n) : n}</th>`).join("");
  const body = rows.map((r) => `<tr  ${row ?? ""}>${names.map((n) => `<td${at(style.edge, cell)}>${shown(r[n])}</td>`).join("")}</tr>`).join("");
  return `<table${at("border-spacing:0; font-family:helvetica,arial,sans-serif", tag)}>${caption ? `<caption>${caption}</caption>` : ""}<thead${at(`${style.edge}; text-align:left; color:#888; font-weight:normal`, header)}><tr>${head}</tr></thead><tbody>${body}</tbody></table>`;
};

// ---------------------------------------------------------------- XML

/** An XML text as an object: attributes beside the tags inside, unless `mergeAttrs` is false. */
export const fromXml = (text, options = {}) => {
  const { explicitArray = false, mergeAttrs = true, explicitRoot = true, attrkey = "$", charkey = "_", normalize, trim, normalizeTags, ignoreAttrs } = options;
  if (typeof text !== "string" || !text.trim()) throw fail("There is no XML to read.");
  const named = (tag) => (normalizeTags ? tag.toLowerCase() : tag);
  const add = (o, name, value) => {
    if (!(name in o)) o[name] = explicitArray ? [value] : value;
    else o[name] = [o[name], value].flat(1);
  };
  const read = (node) => {
    const o = {};
    const attrs = ignoreAttrs ? [] : Object.entries(node.attrs);
    if (mergeAttrs) for (const [name, value] of attrs) add(o, name, value);
    else if (attrs.length) o[attrkey] = Object.fromEntries(attrs);
    let said = "";
    for (const one of node.inside) {
      if (typeof one === "string") said += one;
      else add(o, named(one.tag), read(one));
    }
    if (!said.trim()) said = "";
    if (normalize) said = said.replace(/\s{2,}/g, " ").trim();
    if (trim) said = said.trim();
    if (!Object.keys(o).length) return said;
    return said ? { ...o, [charkey]: said } : o;
  };
  const root = tree(text.replace(/^\ufeff/, ""), true).inside.filter((one) => typeof one !== "string");
  if (root.length !== 1) throw fail("The XML does not read: it needs one tag around everything.");
  const made = read(root[0]);
  return explicitRoot ? { [named(root[0].tag)]: made } : made;
};

const inXml = (text) => text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
/** An object as XML: its only field is the tag around everything, or `rootName` is. */
export const toXml = (value, options = {}) => {
  const { rootName = "root", headless, cdata, attrkey = "$", charkey = "_" } = options;
  const said = (v) => (cdata && /[&<>]/.test(v) ? `<![CDATA[${v}]]>` : inXml(v));
  const attr = (o) => Object.entries(o?.[attrkey] ?? {}).map(([k, v]) => ` ${k}="${inXml(String(v)).replaceAll('"', "&quot;")}"`).join("");
  const parts = (v, pad) => {
    if (Array.isArray(v)) return v.flatMap((one) => parts(one, pad));
    if (!isObject(v)) return v === null || v === undefined || v === "" ? [] : [said(String(v))];
    return Object.entries(v).filter(([k]) => k !== attrkey).flatMap(([k, one]) =>
      k === charkey ? [said(String(one))] : (Array.isArray(one) ? one : [one]).map((each) => tag(k, each, pad)));
  };
  const tag = (name, v, pad) => {
    const inside = parts(v, `${pad}  `);
    const start = `<${name}${isObject(v) ? attr(v) : ""}`;
    if (!inside.length) return `${start}/>`;
    const short = inside.length === 1 && (!isObject(v) || charkey in v) && !Array.isArray(v);
    return short ? `${start}>${inside[0]}</${name}>` : `${start}>\n${inside.map((one) => `${pad}  ${one}\n`).join("")}${pad}</${name}>`;
  };
  const names = Object.keys(value ?? {});
  const one = names.length === 1 && rootName === "root";
  const made = one ? tag(names[0], value[names[0]], "") : tag(rootName, value, "");
  return `${headless ? "" : '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'}${made}`;
};

// ---------------------------------------------------------------- dates

const TOKENS = { YYYY: "yyyy", YY: "yy", Q: "q", MMMM: "MMMM", MMM: "MMM", MM: "MM", M: "M", WW: "WW", W: "W", DDDD: "ooo", DDD: "o", DD: "dd", D: "d", dddd: "EEEE", ddd: "EEE", E: "E", HH: "HH", H: "H", hh: "hh", h: "h", mm: "mm", m: "m", ss: "ss", s: "s", SSS: "SSS", ZZ: "ZZZ", Z: "ZZ", A: "a", X: "X", x: "x" };
const MOMENT = /\[([^\]]*)\]|Do|YYYY|YY|Q|M{1,4}|WW?|D{1,4}|dddd|ddd|E|HH?|hh?|mm?|ss?|SSS|ZZ?|A|a|X|x|[\s\S]/g;
const ending = (n) => ({ one: "st", two: "nd", few: "rd" })[new Intl.PluralRules("en", { type: "ordinal" }).select(n)] ?? "th";
/** A date written as `DD/MM/YYYY HH:mm`, n8n's old way. */
const inMoment = (at, format) =>
  format.replace(MOMENT, (mark, literal) => {
    if (literal !== undefined) return literal;
    if (mark === "Do") return `${at.day}${ending(at.day)}`;
    if (mark === "a") return at.toFormat("a").toLowerCase();
    return TOKENS[mark] ? at.toFormat(TOKENS[mark], { locale: "en" }) : mark;
  });
const asLuxon = (format) => format.replace(MOMENT, (mark, literal) => (literal !== undefined ? `'${literal}'` : (TOKENS[mark] ?? mark)));

/** A date from whatever a step had: a date, a number, or a text, read in `zone` when it names none. */
const readDate = (DateTime, value, { from, zone = "utc" } = {}) => {
  if (DateTime.isDateTime(value)) return value;
  if (value instanceof Date) return DateTime.fromMillis(value.getTime(), { zone });
  const text = String(value ?? "").trim();
  const number = /^-?\d+(\.\d+)?$/.test(text) && !from ? Number(text) : NaN;
  if (!Number.isNaN(number)) return DateTime.fromMillis(text.replace("-", "").length > 11 ? number : number * 1000, { zone });
  const tries = from ? [DateTime.fromFormat(text, from, { zone })] : [DateTime.fromISO(text, { zone }), DateTime.fromSQL(text, { zone }), DateTime.fromRFC2822(text, { zone }), DateTime.fromHTTP(text, { zone })];
  let at = tries.find((one) => one.isValid);
  if (!at && !from && !Number.isNaN(Date.parse(text))) at = DateTime.fromMillis(Date.parse(text), { zone });
  if (!at) throw fail(`"${text}" is not a date${from ? ` written as ${from}` : ""}.`);
  return at;
};
const signed = (operation) => (operation === "subtract" || operation === "subtractFromDate" ? -1 : 1);

/** The Date & Time step up to n8n's version 1: moment's marks, and UTC. */
export const oldDate = (DateTime, { value, action, operation, duration, unit = "days", format = "MM/DD/YYYY", from, fromZone, toZone }) => {
  const at = readDate(DateTime, value, { from: from ? asLuxon(from) : undefined, zone: fromZone || "utc" });
  if (action === "calculate") return at.toUTC().plus({ [unit]: signed(operation) * Number(duration ?? 0) }).toISO();
  return inMoment(at.setZone(toZone || "utc"), format);
};

/** The Date & Time step from version 2 on: Luxon's marks, and the workflow's time zone. */
export const newDate = (DateTime, { operation = "getCurrentDate", zone, ...given }) => {
  const own = zone || DateTime.now().zoneName;
  const at = (value) => readDate(DateTime, value, { from: given.from });
  if (operation === "getCurrentDate") {
    const now = DateTime.now().setZone(own);
    return (given.time === false ? now.startOf("day") : now).toISO();
  }
  if (operation === "addToDate" || operation === "subtractFromDate") {
    return at(given.value).setZone(own).plus({ [given.unit ?? "days"]: signed(operation) * Number(given.duration ?? 0) }).toISO();
  }
  if (operation === "formatDate") {
    const date = at(given.value).setZone(given.inZone ? own : "utc");
    return date.toFormat(given.format ?? "MM/dd/yyyy");
  }
  if (operation === "roundDate") {
    const unit = given.unit ?? "month";
    const start = at(given.value).setZone(own).startOf(unit);
    return (given.up ? start.plus({ [unit]: 1 }) : start).toISO();
  }
  if (operation === "getTimeBetweenDates") {
    const between = at(given.end).diff(at(given.start), given.units ?? ["day"]);
    return given.iso ? between.toISO() : between.toObject();
  }
  const part = given.part ?? "month";
  const date = at(given.value).setZone(own);
  return part === "week" ? date.weekNumber : date.get(part);
};
