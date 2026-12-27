// The search runs in the browser, on search.json: one entry for each section of each page,
// written by `blokctl reference`.
export type Entry = { page: string; heading: string; href: string; text: string };
export type Hit = Entry & { excerpt: string };

let loading: Promise<Entry[]> | undefined;

export function entries(): Promise<Entry[]> {
  loading ??= fetch("/search.json")
    .then((res) => {
      if (!res.ok) throw new Error(`search.json answered ${res.status}`);
      return res.json() as Promise<Entry[]>;
    })
    .catch((error) => {
      loading = undefined; // the next search asks again
      throw error;
    });
  return loading;
}

function excerpt(text: string, words: string[]): string {
  const lower = text.toLowerCase();
  const at = Math.min(...words.map((w) => lower.indexOf(w)).filter((i) => i >= 0), text.length);
  const start = at === text.length ? 0 : Math.max(0, lower.lastIndexOf(" ", Math.max(0, at - 40)) + 1);
  const cut = text.slice(start, start + 140);
  return `${start > 0 ? "… " : ""}${cut}${start + 140 < text.length ? " …" : ""}`;
}

/** Every word has to be somewhere in the entry; titles weigh more than text, whole words more than parts. */
export function find(all: Entry[], query: string, limit = 12): Hit[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [];
  const scored: { entry: Entry; score: number }[] = [];
  for (const entry of all) {
    const page = entry.page.toLowerCase();
    const heading = entry.heading.toLowerCase();
    const text = entry.text.toLowerCase();
    let score = 0;
    for (const word of words) {
      const whole = (where: string) => ` ${where.replace(/[^\p{L}\p{N}@/.-]+/gu, " ")} `.includes(` ${word} `);
      const here =
        (heading.includes(word) ? (whole(heading) ? 40 : 20) : 0) +
        (page.includes(word) ? (whole(page) ? 24 : 12) : 0) +
        (text.includes(word) ? (whole(text) ? 6 : 3) : 0);
      if (here === 0) {
        score = 0;
        break;
      }
      score += here;
    }
    if (score === 0) continue;
    if (heading === query.toLowerCase().trim()) score += 60;
    if (!entry.href.includes("#")) score += 10; // the page itself before its sections
    if (entry.href.startsWith("/docs/reference-")) score -= 8; // a guide explains, the reference lists
    scored.push({ entry, score });
  }
  scored.sort((a, b) => b.score - a.score);
  return scored.slice(0, limit).map(({ entry }) => ({ ...entry, excerpt: excerpt(entry.text, words) }));
}
