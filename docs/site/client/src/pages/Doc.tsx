// One documentation page. The props are what workflows/v1/render/render.json returns
// (`BlokPages["Doc"]`, typed in .blok/pages.d.ts): `html` is already safe, since
// markdown/render@1 sanitizes what it renders.
import { Head, Link } from "@inertiajs/react";

type NavPage = { slug: string; title: string; href: string };
type NavSection = { section: string; pages: NavPage[] };

export default function Doc({ slug, title, html, nav }: BlokPages["Doc"]) {
  const sections = nav as NavSection[];
  const current = String(slug);
  return (
    <div style={{ display: "flex", gap: "2rem", maxWidth: "72rem", margin: "0 auto", padding: "1.5rem", fontFamily: "system-ui, sans-serif", lineHeight: 1.6 }}>
      <Head title={`${String(title)} · BLOK`} />
      <nav style={{ minWidth: "14rem" }}>
        <Link href="/" style={{ fontWeight: 700, fontSize: "1.25rem" }}>BLOK docs</Link>
        {sections.map((s) => (
          <div key={s.section}>
            <h4>{s.section}</h4>
            <ul style={{ listStyle: "none", padding: 0 }}>
              {s.pages.map((p) => (
                <li key={p.slug}>
                  <Link href={p.href} style={{ fontWeight: p.slug === current ? 700 : 400 }}>{p.title}</Link>
                </li>
              ))}
            </ul>
          </div>
        ))}
      </nav>
      <article style={{ minWidth: 0, flex: 1 }} dangerouslySetInnerHTML={{ __html: html }} />
    </div>
  );
}
