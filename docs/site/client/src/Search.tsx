import { router } from "@inertiajs/react";
import { type KeyboardEvent, useEffect, useMemo, useRef, useState } from "react";
import { type Entry, entries, find } from "./lib/search";

export function Search({ onClose }: { onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [all, setAll] = useState<Entry[]>([]);
  const [failed, setFailed] = useState(false);
  const [query, setQuery] = useState("");
  const [at, setAt] = useState(0);
  const hits = useMemo(() => find(all, query), [all, query]);

  const load = () => {
    setFailed(false);
    entries().then(setAll, () => setFailed(true));
  };
  useEffect(() => {
    dialog.current?.showModal();
    load();
  }, []);
  useEffect(() => {
    dialog.current?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" });
  }, [at]);

  const go = (href: string) => {
    onClose();
    router.visit(href);
  };
  const keys = (event: KeyboardEvent) => {
    if (event.key === "ArrowDown") setAt(Math.min(at + 1, hits.length - 1));
    else if (event.key === "ArrowUp") setAt(Math.max(at - 1, 0));
    else if (event.key === "Enter" && hits[at]) go(hits[at].href);
    else return;
    event.preventDefault();
  };

  return (
    <dialog ref={dialog} className="search" aria-label="Search the documentation" onClose={onClose}
      onClick={(event) => event.target === dialog.current && onClose()}>
      <div onKeyDown={keys}>
        <input
          autoFocus
          type="text"
          role="combobox"
          aria-expanded={hits.length > 0}
          aria-controls="hits"
          aria-activedescendant={hits[at] ? `hit-${at}` : undefined}
          aria-label="Search the documentation"
          placeholder="Search guides, commands and fields"
          autoComplete="off"
          spellCheck={false}
          value={query}
          onChange={(event) => {
            setQuery(event.target.value);
            setAt(0);
          }}
        />
        <ul id="hits" role="listbox" aria-label="Results">
          {hits.map((hit, i) => (
            <li key={hit.href} id={`hit-${i}`} role="option" aria-selected={i === at} onMouseMove={() => i !== at && setAt(i)}>
              <a href={hit.href} tabIndex={-1} onClick={(event) => {
                if (event.metaKey || event.ctrlKey || event.shiftKey) return;
                event.preventDefault();
                go(hit.href);
              }}>
                <strong>{hit.heading}</strong>
                {hit.heading !== hit.page && <span>{hit.page}</span>}
                <p>{hit.excerpt}</p>
              </a>
            </li>
          ))}
        </ul>
        {failed ? (
          <p className="search-note" role="alert">
            The search did not load. <button type="button" onClick={load}>Try again</button>
          </p>
        ) : (
          query.trim() !== "" && all.length > 0 && hits.length === 0 && (
            <p className="search-note" role="status">Nothing has all of these words. Try fewer.</p>
          )
        )}
      </div>
    </dialog>
  );
}
