// One documentation page. The props are what workflows/v1/render/render.json returns
// (`BlokPages["Doc"]`, typed in .blok/pages.d.ts): `html` is already safe, since
// markdown/render@1 sanitizes what it renders.
import { Head, Link, router } from "@inertiajs/react";
import { type MouseEvent, useEffect, useMemo, useState } from "react";
import { Home } from "../Home";
import { Menu, type NavPage, type NavSection } from "../Menu";
import { article, type Heading } from "../lib/article";
import { Search } from "../Search";
import { TopBar } from "../TopBar";

const REPO = "https://github.com/well-prado/blok";

export default function Doc({ slug, title, description, source, html, nav }: BlokPages["Doc"]) {
  const sections = nav as NavSection[];
  const current = String(slug);
  const home = current === "index";
  const [menu, setMenu] = useState(false);
  const [search, setSearch] = useState(false);
  const body = useMemo(() => article(String(html)), [html]);
  const pageTitle = home ? "BLOK 3 documentation" : `${String(title)} · BLOK 3 docs`;

  useEffect(() => setMenu(false), [current]);
  useEffect(() => {
    const open = (event: KeyboardEvent) => {
      const typing = event.target instanceof HTMLElement && event.target.closest("input, textarea, [contenteditable]");
      if ((event.key === "k" && (event.metaKey || event.ctrlKey)) || (event.key === "/" && !typing)) {
        event.preventDefault();
        setSearch(true);
      }
    };
    window.addEventListener("keydown", open);
    return () => window.removeEventListener("keydown", open);
  }, []);

  return (
    <>
      <Head title={pageTitle}>
        <meta head-key="description" name="description" content={String(description)} />
        <meta head-key="og:title" property="og:title" content={pageTitle} />
        <meta head-key="og:description" property="og:description" content={String(description)} />
        <link head-key="icon" rel="icon" type="image/svg+xml" href="/favicon.svg" />
      </Head>
      <a className="skip" href="#content">Skip to the content</a>
      <TopBar menuOpen={menu} onMenu={() => setMenu(!menu)} onSearch={() => setSearch(true)} />
      <div className={home ? "shell shell-home" : "shell"}>
        <Menu sections={sections} current={current} open={menu} />
        {home ? (
          <Home sections={sections} />
        ) : (
          <>
            <main id="content">
              <article className="prose" onClick={followOrCopy} dangerouslySetInnerHTML={{ __html: body.html }} />
              <PageEnd sections={sections} current={current} source={String(source)} />
            </main>
            <OnThisPage key={current} headings={body.headings} />
          </>
        )}
      </div>
      {search && <Search onClose={() => setSearch(false)} />}
    </>
  );
}

/** Links of the article stay in the page app, and a Copy button copies its block. */
function followOrCopy(event: MouseEvent<HTMLElement>) {
  const target = event.target as HTMLElement;
  const button = target.closest<HTMLButtonElement>("button.copy");
  if (button) {
    const code = button.parentElement?.querySelector("pre")?.textContent ?? "";
    const say = (text: string) => {
      button.textContent = text;
      setTimeout(() => (button.textContent = "Copy"), 1600);
    };
    navigator.clipboard.writeText(code).then(() => say("Copied"), () => say("Not copied"));
    return;
  }
  const link = target.closest("a");
  const plainClick = event.button === 0 && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey;
  if (!link || !plainClick || link.origin !== window.location.origin) return;
  const samePage = link.pathname === window.location.pathname;
  if (samePage || !(link.pathname === "/" || link.pathname.startsWith("/docs/"))) return;
  event.preventDefault();
  router.visit(link.href);
}

function PageEnd({ sections, current, source }: { sections: NavSection[]; current: string; source: string }) {
  const pages = sections.flatMap((s) => s.pages);
  const at = pages.findIndex((p) => p.slug === current);
  const step = (page: NavPage | undefined, label: string) =>
    page ? (
      <Link href={page.href} className={`step step-${label.toLowerCase()}`}>
        <span>{label}</span>
        {page.title}
      </Link>
    ) : (
      <span />
    );
  return (
    <footer className="page-end">
      <nav aria-label="Previous and next page">
        {step(pages[at - 1], "Previous")}
        {step(pages[at + 1], "Next")}
      </nav>
      <p>
        <a href={`${REPO}/blob/main/${source}`}>This page on GitHub</a>
        <a href={`${REPO}/issues`}>Report a problem</a>
      </p>
    </footer>
  );
}

function OnThisPage({ headings }: { headings: Heading[] }) {
  const [active, setActive] = useState("");
  // A generated reference has a heading for each command: its list shows only the first level.
  const shown = headings.length > 24 ? headings.filter((h) => h.level === 2) : headings;
  useEffect(() => {
    const read = () => {
      const passed = headings.filter((h) => (document.getElementById(h.id)?.getBoundingClientRect().top ?? 1e9) < 120);
      setActive(passed.at(-1)?.id ?? "");
    };
    read();
    window.addEventListener("scroll", read, { passive: true });
    return () => window.removeEventListener("scroll", read);
  }, [headings]);
  if (shown.length < 2) return <div className="toc" />;
  return (
    <nav className="toc" aria-label="On this page">
      <p>On this page</p>
      <ul>
        {shown.map((h) => (
          <li key={h.id} className={h.level === 3 ? "sub" : undefined}>
            <a href={`#${h.id}`} aria-current={h.id === active ? "true" : undefined}>{h.text}</a>
          </li>
        ))}
      </ul>
    </nav>
  );
}
