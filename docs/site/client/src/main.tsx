import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "./style.css";
import { createInertiaApp } from "@inertiajs/react";

try {
  const theme = localStorage.getItem("theme");
  if (theme === "light" || theme === "dark") document.documentElement.dataset.theme = theme;
} catch {
  // A browser that keeps nothing follows the system's colors.
}

// No `resolve`: the BLOK Vite plugin (through @inertiajs/vite) finds src/pages/**/*.tsx. No
// `setup` either: Inertia mounts the app itself, and hydrates a page the server rendered (SSR)
// rather than rendering it again.
void createInertiaApp({});
