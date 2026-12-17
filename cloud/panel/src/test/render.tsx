import { QueryClient } from "@tanstack/react-query";
import { render } from "@testing-library/react";
import { App } from "@/App";
import type { Api } from "@/lib/api";
import { createMockApi } from "@/lib/mock";

/** The app on the mock API at `path`, signed in unless `signedIn` is false. */
export function renderApp(path: string, opts: { signedIn?: boolean; signupOpen?: boolean; api?: Api } = {}) {
	if (opts.signedIn !== false) localStorage.setItem("blokcloud.refresh", "rt_mock");
	history.replaceState(null, "", path);
	const api = opts.api ?? createMockApi({ latency: 0, signupOpen: opts.signupOpen });
	const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	return { api, ...render(<App api={api} client={client} />) };
}
