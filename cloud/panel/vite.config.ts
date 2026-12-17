import path from "node:path";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

// The control plane (`blokctl dev` in cloud/) serves the API; `serve` serves
// cloud/public/ as the SPA, so the build lands there.
const api = process.env.BLOK_CLOUD_API ?? "http://127.0.0.1:3000";

export default defineConfig({
	plugins: [react(), tailwindcss()],
	resolve: { alias: { "@": path.resolve(import.meta.dirname, "./src") } },
	build: { outDir: "../public", emptyOutDir: true },
	server: {
		port: 5180,
		proxy: { "/v1": api, "/auth": api },
	},
	test: {
		environment: "jsdom",
		globals: true,
		setupFiles: ["./src/test/setup.ts"],
		include: ["src/**/*.test.{ts,tsx}"],
	},
});
