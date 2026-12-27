import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "./ds/tokens.css";
import "./ds/components.css";
import "./ds/extra.css";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { ApiError, takeKey } from "./api/client";
import { applyTheme } from "./lib/stored";
import { router } from "./routes";

takeKey(location, history, sessionStorage);
applyTheme();

const cache = new QueryClient({
	defaultOptions: {
		queries: {
			staleTime: 1_000,
			// A refusal stays one, and the shell itself waits for an app that stopped.
			retry: (times, error) => times < 2 && error instanceof ApiError && error.status >= 500,
		},
	},
});

const place = document.getElementById("root");
if (place) {
	createRoot(place).render(
		<StrictMode>
			<QueryClientProvider client={cache}>
				<RouterProvider router={router} />
			</QueryClientProvider>
		</StrictMode>,
	);
}
