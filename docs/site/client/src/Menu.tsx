import { Link } from "@inertiajs/react";
import { useEffect, useRef } from "react";

export type NavPage = { slug: string; title: string; href: string };
export type NavSection = { section: string; pages: NavPage[] };

/** The menu of every page: a column beside the text, and a sheet under the bar on a phone. */
export function Menu({ sections, current, open }: { sections: NavSection[]; current: string; open: boolean }) {
  const here = useRef<HTMLAnchorElement>(null);
  const box = useRef<HTMLElement>(null);
  useEffect(() => {
    const link = here.current;
    const column = box.current;
    if (!link || !column) return;
    const outside = link.offsetTop < column.scrollTop || link.offsetTop > column.scrollTop + column.clientHeight - 40;
    if (outside) column.scrollTop = link.offsetTop - column.clientHeight / 3;
  }, [current, open]);
  return (
    <nav id="menu" ref={box} className="menu" data-open={open || undefined} aria-label="Documentation">
      {sections.map((s) => (
        <section key={s.section}>
          <h2>{s.section}</h2>
          <ul>
            {s.pages.map((p) => (
              <li key={p.slug}>
                <Link
                  ref={p.slug === current ? here : undefined}
                  href={p.href}
                  aria-current={p.slug === current ? "page" : undefined}
                >
                  {p.title}
                </Link>
              </li>
            ))}
          </ul>
        </section>
      ))}
    </nav>
  );
}
