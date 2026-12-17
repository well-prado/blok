import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import "./app.css";
import { createHttpApi } from "./lib/api";

// VITE_MOCK is replaced at build time, so a production build never loads the mock.
async function boot() {
	const api =
		import.meta.env.VITE_MOCK === "1"
			? (await import("./lib/mock")).createMockApi({ speed: Number(import.meta.env.VITE_MOCK_SPEED ?? 1) })
			: createHttpApi();
	createRoot(document.getElementById("root") as HTMLElement).render(
		<StrictMode>
			<App api={api} />
		</StrictMode>,
	);
}

boot();
