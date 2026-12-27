import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "./ds/tokens.css";
import "./ds/components.css";
import "./ds/extra.css";
import { MutationCache, QueryCache, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { ApiError, takeKey } from "./api/client";
import { LOCALE } from "./lib/lang";
import { applyLooks } from "./lib/looks";
import { router } from "./routes";

document.documentElement.lang = LOCALE;
takeKey(location, history, sessionStorage);
applyLooks();

/** A key cancelled or past its end: the app is asked once who is in, and the shell shows the sign-in. */
const out = (error: unknown) => {
	if (error instanceof ApiError && error.status === 401) cache.invalidateQueries({ queryKey: ["about"] });
};

const cache: QueryClient = new QueryClient({
	queryCache: new QueryCache({ onError: out }),
	mutationCache: new MutationCache({ onError: out }),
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
