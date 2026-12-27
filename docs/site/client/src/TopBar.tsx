import { Link } from "@inertiajs/react";
import { useEffect, useState } from "react";

const MARK =
  "M20.71 11.2a1.44 1.44 0 0 0-1.42 0l-3.29 1.85c-.46.26-.75.75-.75 1.27v3.36c0 .53.29 1.02.75 1.27l3.29 1.85c.44.25.98.25 1.42 0l3.29-1.85c.46-.25.75-.74.75-1.27v-3.36c0-.52-.29-1.01-.75-1.27l-3.29-1.85Zm8.38.55c0-.53-.28-1.02-.74-1.27l-7.64-4.29a1.44 1.44 0 0 0-1.42 0l-7.64 4.29c-.46.25-.74.74-.74 1.27v8.5c0 .53.28 1.02.74 1.27l7.64 4.29c.44.25.98.25 1.42 0l7.64-4.29c.46-.25.74-.74.74-1.27v-8.5Z";
const PORT_LEFT =
  "M4.58 11.1c.28-.28.74-.28 1.02 0l4.37 4.39c.28.28.28.74 0 1.02L5.6 20.9c-.28.28-.74.28-1.02 0L.21 16.51a.72.72 0 0 1 0-1.02L4.58 11.1Z";
const PORT_RIGHT =
  "M34.4 11.1c.28-.28.74-.28 1.02 0l4.37 4.39c.28.28.28.74 0 1.02l-4.37 4.39c-.28.28-.74.28-1.02 0l-4.37-4.39a.72.72 0 0 1 0-1.02l4.37-4.39Z";

export function TopBar({ menuOpen, onMenu, onSearch }: { menuOpen: boolean; onMenu: () => void; onSearch: () => void }) {
  return (
    <header className="bar">
      <button type="button" className="icon menu-button" aria-expanded={menuOpen} aria-controls="menu" onClick={onMenu}>
        <span className="sr">Menu</span>
        <svg viewBox="0 0 18 18" aria-hidden="true">
          <path d={menuOpen ? "M4 4l10 10M14 4 4 14" : "M2.5 5.5h13M2.5 12.5h13"} />
        </svg>
      </button>
      <Link href="/" className="brand">
        <svg viewBox="0 0 40 32" aria-hidden="true">
          <path d={PORT_LEFT} />
          <path fillRule="evenodd" clipRule="evenodd" d={MARK} />
          <path d={PORT_RIGHT} />
        </svg>
        BLOK <span>docs</span>
      </Link>
      <button type="button" className="search-button" onClick={onSearch}>
        <svg viewBox="0 0 18 18" aria-hidden="true">
          <path d="M8 13A5 5 0 1 0 8 3a5 5 0 0 0 0 10ZM11.8 11.8 15 15" />
        </svg>
        <span>Search</span>
        <kbd>/</kbd>
      </button>
      <nav aria-label="BLOK">
        <a href="https://cloud.tetrix.pro">BLOK Cloud</a>
        <a href="https://github.com/well-prado/blok">GitHub</a>
      </nav>
      <Theme />
    </header>
  );
}

/** Light or dark. Until somebody chooses, the page follows the system. */
function Theme() {
  const [dark, setDark] = useState(false);
  useEffect(() => {
    const chosen = document.documentElement.dataset.theme;
    setDark(chosen ? chosen === "dark" : window.matchMedia("(prefers-color-scheme: dark)").matches);
  }, []);
  const change = () => {
    const next = dark ? "light" : "dark";
    document.documentElement.dataset.theme = next;
    try {
      localStorage.setItem("theme", next);
    } catch {
      // A browser that keeps nothing: the choice lasts until the page is left.
    }
    setDark(!dark);
  };
  return (
    <button type="button" className="icon" onClick={change}>
      <span className="sr">{dark ? "Use light colors" : "Use dark colors"}</span>
      <svg viewBox="0 0 18 18" aria-hidden="true">
        {dark ? (
          <path d="M9 12.2a3.2 3.2 0 1 0 0-6.4 3.2 3.2 0 0 0 0 6.400ZM9 1.800v1.400M9 14.800v1.400M1.8 9h1.400M14.8 9h1.400M3.9 3.900l1 1M13.1 13.100l1 1M3.9 14.100l1-1M13.1 4.900l1-1" />
        ) : (
          <path d="M15 10.600A6.4 6.4 0 0 1 7.4 3 6.4 6.4 0 1 0 15 10.600Z" />
        )}
      </svg>
    </button>
  );
}
