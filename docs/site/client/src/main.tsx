import { createInertiaApp } from "@inertiajs/react";

// No `resolve`: the BLOK Vite plugin (through @inertiajs/vite) finds src/pages/**/*.tsx. No
// `setup` either: Inertia mounts the app itself, and hydrates a page the server rendered (SSR)
// rather than rendering it again.
void createInertiaApp({});
