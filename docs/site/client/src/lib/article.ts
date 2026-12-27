// What turns the safe HTML of markdown/render@1 into an article: ids on the headings (the same
// anchors GitHub makes, so the links in docs/ work in both places), the list of headings, colored
// code, file names over the code that is a file, and node ids drawn as blocks. Plain text in,
// plain text out, so the server and the browser write the same page.
import hljs from "highlight.js/lib/core";
import bash from "highlight.js/lib/languages/bash";
import csharp from "highlight.js/lib/languages/csharp";
import dart from "highlight.js/lib/languages/dart";
import elixir from "highlight.js/lib/languages/elixir";
import go from "highlight.js/lib/languages/go";
import ini from "highlight.js/lib/languages/ini";
import java from "highlight.js/lib/languages/java";
import javascript from "highlight.js/lib/languages/javascript";
import json from "highlight.js/lib/languages/json";
import kotlin from "highlight.js/lib/languages/kotlin";
import php from "highlight.js/lib/languages/php";
import python from "highlight.js/lib/languages/python";
import ruby from "highlight.js/lib/languages/ruby";
import rust from "highlight.js/lib/languages/rust";
import sql from "highlight.js/lib/languages/sql";
import swift from "highlight.js/lib/languages/swift";
import typescript from "highlight.js/lib/languages/typescript";
import xml from "highlight.js/lib/languages/xml";
import yaml from "highlight.js/lib/languages/yaml";

const LANGUAGES = {
  bash, csharp, dart, elixir, go, ini, java, javascript, json, kotlin, php, python, ruby, rust,
  sql, swift, typescript, xml, yaml,
};
for (const [name, language] of Object.entries(LANGUAGES)) hljs.registerLanguage(name, language);

export type Heading = { id: string; text: string; level: number };

const ENTITIES: Record<string, string> = { "&lt;": "<", "&gt;": ">", "&quot;": '"', "&#39;": "'", "&#x27;": "'", "&amp;": "&" };
const decode = (text: string) => text.replace(/&(?:lt|gt|quot|#39|#x27|amp);/g, (e) => ENTITIES[e] ?? e);
const escape = (text: string) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");

/** GitHub's anchor for a heading. `heading_slug` in crates/blok-cli/src/site_content.rs is its twin. */
export function slugOf(text: string): string {
  return text.trim().toLowerCase().replace(/[^\p{L}\p{N}_\- ]/gu, "").replace(/ /g, "-");
}

function withHeadings(html: string): { html: string; headings: Heading[] } {
  const seen = new Map<string, number>();
  const headings: Heading[] = [];
  const out = html.replace(/<h([1-6])>([\s\S]*?)<\/h\1>/g, (_, n: string, inner: string) => {
    const text = decode(inner.replace(/<[^>]+>/g, "")).trim();
    const base = slugOf(text);
    const times = seen.get(base) ?? 0;
    seen.set(base, times + 1);
    const id = times === 0 ? base : `${base}-${times}`;
    const level = Number(n);
    if (level === 2 || level === 3) headings.push({ id, text, level });
    if (level === 1) return `<h1 id="${id}">${inner}</h1>`;
    return `<h${n} id="${id}">${inner}<a class="anchor" href="#${id}" aria-label="Link to this section">#</a></h${n}>`;
  });
  return { html: out, headings };
}

function colored(code: string, language: string): string {
  const text = decode(code);
  return language && hljs.getLanguage(language) ? hljs.highlight(text, { language, ignoreIllegals: true }).value : escape(text);
}

const BLOCK = /(?:<p><code>([^<\n]+)<\/code><\/p>\s*)?<pre><code(?: class="language-([^"\s]+)[^"]*")?>([\s\S]*?)<\/code><\/pre>/g;

function withCode(html: string): string {
  return html.replace(BLOCK, (_, file: string | undefined, language: string | undefined, code: string) => {
    const name = file ?? "";
    const label = name ? `<figcaption>${name}</figcaption>` : "";
    const copy = '<button type="button" class="copy">Copy</button>';
    return `<figure class="code">${label}${copy}<pre tabindex="0"><code>${colored(code, language ?? "")}</code></pre></figure>`;
  });
}

const NODE_ID = /<code>((?:[a-z0-9-]+\/)+[a-z0-9-]+@\d+)<\/code>/g;

export function article(html: string): { html: string; headings: Heading[] } {
  const parts = withHeadings(html);
  const body = withCode(parts.html)
    .replace(NODE_ID, '<code class="node">$1</code>')
    .replace(/<table>/g, '<div class="table"><table>')
    .replace(/<\/table>/g, "</table></div>");
  return { html: body, headings: parts.headings };
}
