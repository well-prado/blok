import path from "node:path";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

// `blokctl` serves the build under this address and puts nothing else there.
const BASE = "/__blok/studio/";

export default defineConfig({
	base: BASE,
	plugins: [react()],
	resolve: { alias: { "@": path.resolve(import.meta.dirname, "src") } },
	server: {
		port: 5555,
		proxy: {
			// Everything of BLOK's but the Studio itself, which Vite serves here.
			"^/__blok/(?!studio/)": { target: process.env.BLOK_URL ?? "http://127.0.0.1:3000", timeout: 0 },
			// Where a service sends the person back to after signing in.
			"/.well-known/blok/": process.env.BLOK_URL ?? "http://127.0.0.1:3000",
		},
	},
	// Fonts stay files: the page may load them only from its own address.
	build: { assetsInlineLimit: 0 },
	test: { environment: "jsdom", setupFiles: "src/test/portuguese.ts", include: ["src/**/*.test.{ts,tsx}"] },
});
