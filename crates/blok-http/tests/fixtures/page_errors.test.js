// What `src/page_errors.js` decides, on a document of a few lines: run by `tests/page_errors.rs`.
import { expect, test } from "bun:test";

const SOURCE = await Bun.file(new URL("../../src/page_errors.js", import.meta.url)).text();

class Node extends EventTarget {
  children = [];
  dataset = {};
  isConnected = true;
  constructor(tag) { super(); this.tagName = tag.toUpperCase(); }
  append(...nodes) { for (const n of nodes) { this.children.push(n); if (n instanceof Node) n.parent = this; } }
  remove() { this.parent.children = this.parent.children.filter((n) => n !== this); }
  attachShadow() { return Object.assign(new Node("shadow"), { host: this }); }
  setAttribute() {}
  showModal() {}
  get text() { return this.children.map((n) => (n instanceof Node ? n.text : n)).join(" ").trim(); }
  find(tag) { return this.children.flatMap((n) => (n instanceof Node ? [...(n.tagName === tag ? [n] : []), ...n.find(tag)] : [])); }
}

/** A page with the script in it. `ready`: what each question to /ready answers, the last one repeated. */
function page({ ready = [true], stored = {} } = {}) {
  const shadow = [];
  const opened = [];
  const asked = [];
  const doc = Object.assign(new EventTarget(), {
    readyState: "complete", documentElement: { lang: "en" }, body: new Node("body"),
    createElement: (tag) => {
      const node = new Node(tag);
      const attach = node.attachShadow.bind(node);
      node.attachShadow = () => { const root = attach(); shadow.push(root); return root; };
      return node;
    },
    getElementById: () => ({ childElementCount: 1 }),
  });
  const own = new EventTarget();
  const window = {
    document: doc, navigator: { onLine: true, language: "en" }, Element: Node,
    location: { href: "https://shop.test/a", pathname: "/a", search: "", assign: (u) => opened.push(u), reload: () => opened.push("reload") },
    sessionStorage: { getItem: (k) => stored[k] ?? null, setItem: (k, v) => { stored[k] = v; } },
    fetch: async (url) => { asked.push(url); return { ok: ready[Math.min(asked.length, ready.length) - 1] }; },
    CSSStyleSheet: class { replaceSync() {} },
    addEventListener: own.addEventListener.bind(own),
    // The waits between two questions pass at once; the "still loading" bar never shows.
    setTimeout: (run, ms) => (ms === 2000 ? setTimeout(run, 0) : 0), clearTimeout: () => {},
  };
  new Function(...Object.keys(window), SOURCE)(...Object.values(window));
  const send = (name, detail) => doc.dispatchEvent(new CustomEvent(`inertia:${name}`, { cancelable: true, detail }));
  const visit = (over) => ({ id: "1", method: "get", url: new URL("https://shop.test/b"), async: false, prefetch: false, ...over });
  /** A visit answered with something that is no page; true when Inertia would open its own window. */
  const fail = (status, over = {}, data = { error: "App replicas are not ready" }, headers = {}) => {
    const v = visit(over);
    send("start", { visit: v });
    const white = send("httpException", { response: { status, headers, data } });
    send("finish", { visit: v });
    return white;
  };
  const lose = () => own.dispatchEvent(new Event("vite:preloadError"));
  return { fail, lose, opened, asked, stored, doc, text: () => shadow[0]?.text ?? "", buttons: () => shadow[0]?.find("BUTTON") ?? [] };
}
// Long enough on a machine busy with other tests: 20 ms was not.
const settle = () => new Promise((r) => setTimeout(r, 200));

test("a visit the app was not up for waits for it and opens once", async () => {
  const p = page({ ready: [false, false, true] });
  expect(p.fail(503)).toBe(false);
  expect(p.text()).toContain("Opening the app");
  await settle();
  expect(p.asked).toHaveLength(3);
  expect(p.opened).toEqual(["https://shop.test/b"]);
});

test("the same visit failing again a moment later opens nothing by itself", async () => {
  const first = page();
  first.fail(503);
  await settle();
  const again = page({ stored: first.stored });
  again.fail(503);
  await settle();
  expect(again.asked).toEqual([]);
  expect(again.opened).toEqual([]);
  expect(again.text()).toContain("The app did not answer");
  expect(again.buttons().map((b) => b.text)).toEqual(["Try again", "Go back"]);
});

test("a write is never sent again: no question, no button that would", async () => {
  for (const method of ["post", "put", "patch", "delete"]) {
    const p = page();
    expect(p.fail(503, { method })).toBe(false);
    await settle();
    expect([p.asked, p.opened]).toEqual([[], []]);
    expect(p.text()).toContain("could not confirm it was saved");
    expect(p.buttons().map((b) => b.text)).toEqual(["Go back"]);
  }
});

test("a refusal says so, with the app's own words, and is not tried again", async () => {
  const p = page();
  p.fail(403, {}, { error: "forbidden", message: "Only the owner sees this." });
  await settle();
  expect(p.text()).toContain("Only the owner sees this.");
  expect(p.buttons().map((b) => b.text)).toEqual(["Go back"]);
  const broken = page();
  broken.fail(500, {}, { error: "unexpected", message: "column x does not exist" });
  expect(broken.text()).not.toContain("column x");
  expect(broken.opened).toEqual([]);
});

test("a poll that fails leaves the page, and says it once", () => {
  const p = page();
  expect(p.fail(503, { async: true })).toBe(false);
  p.fail(503, { async: true });
  expect(p.text().match(/did not load/g)).toHaveLength(1);
  expect(p.opened).toEqual([]);
});

test("the app's own error page and the app's own listener win", () => {
  const p = page();
  expect(p.fail(404, {}, {}, { "x-inertia": "true" })).toBe(true);
  expect(p.text()).toBe("");
  const own = page();
  own.doc.addEventListener("inertia:start", () => {});
  const event = new CustomEvent("inertia:httpException", { cancelable: true, detail: { response: { status: 503, headers: {} } } });
  event.preventDefault();
  own.doc.dispatchEvent(event);
  expect(own.asked).toEqual([]);
});

test("a page's file that did not arrive brings a full load once, and only when the app answers", async () => {
  const p = page({ ready: [false, true] });
  p.lose();
  expect(p.opened).toEqual([]);
  await settle();
  expect([p.asked.length, p.opened]).toEqual([2, ["reload"]]);
  const again = page({ stored: p.stored });
  again.lose();
  await settle();
  expect([again.asked, again.opened]).toEqual([[], []]);
  expect(again.text()).toContain("This page did not load");
});
