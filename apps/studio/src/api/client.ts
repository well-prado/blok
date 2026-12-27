import { HERE } from "@/lib/here";
import { t } from "@/lib/lang";

/** The Studio API of the app this page came from (docs/guides/studio-api.md). */
const V1 = `${HERE}/__blok/api/v1`;
/** The older routes: what acts on one run, dashboards, metrics and logs. */
const APP = `${HERE}/__blok/api`;

const KEY = "blok-studio-key";

export class ApiError extends Error {
	constructor(
		readonly status: number,
		readonly code: string,
		message: string,
		readonly body: Record<string, unknown> = {},
	) {
		super(message);
	}
}

/**
 * `blokctl studio` opens the page with its key after the `#`, which no server sees. It is kept
 * for this tab alone and taken out of the address, so a copied link does not carry it.
 */
export function takeKey(location: Location, history: History, storage: Storage) {
	const params = new URLSearchParams(location.hash.slice(1));
	const key = params.get("key");
	if (!key) return;
	storage.setItem(KEY, key);
	params.delete("key");
	const rest = params.toString();
	history.replaceState(history.state, "", location.pathname + location.search + (rest ? `#${rest}` : ""));
}

export type Query = Record<string, string | number | boolean | string[] | null | undefined>;

export function search(query: Query): string {
	const params = new URLSearchParams();
	for (const [name, value] of Object.entries(query)) {
		if (value == null || value === "") continue;
		for (const one of Array.isArray(value) ? value : [value]) params.append(name, String(one));
	}
	const text = params.toString();
	return text && `?${text}`;
}

export interface Ask {
	method?: "GET" | "POST" | "PUT" | "DELETE";
	query?: Query;
	body?: unknown;
	headers?: Record<string, string>;
	signal?: AbortSignal;
}

async function ask<T>(base: string, path: string, { method = "GET", query = {}, body, headers, signal }: Ask): Promise<T> {
	const key = sessionStorage.getItem(KEY);
	let answer: Response;
	try {
		answer = await fetch(base + path + search(query), {
			method,
			signal,
			headers: {
				accept: "application/json",
				...(body === undefined ? null : { "content-type": "application/json" }),
				...(key ? { "x-blok-studio-key": key } : null),
				...headers,
			},
			body: body === undefined ? undefined : JSON.stringify(body),
		});
	} catch (error) {
		if (signal?.aborted) throw error;
		throw new ApiError(0, "offline", t("O app não respondeu"));
	}
	if (answer.status === 204) return undefined as T;
	const data = (await answer.json().catch(() => null)) as Record<string, unknown> | null;
	if (!answer.ok || !data) {
		const code = typeof data?.error === "string" ? data.error : `http_${answer.status}`;
		const message = typeof data?.message === "string" ? data.message : code;
		throw new ApiError(answer.status, code, message, data ?? {});
	}
	return data as T;
}

export const v1 = <T>(path: string, options: Ask = {}) => ask<T>(V1, path, options);
export const app = <T>(path: string, options: Ask = {}) => ask<T>(APP, path, options);

export const liveUrl = (query: Query) => `${V1}/live${search(query)}`;
export const exportUrl = (query: Query) => `${V1}/runs/export${search(query)}`;

/** The slashes of a workflow or node id stay as they are in an address. */
export const idPath = (id: string) => id.split("/").map(encodeURIComponent).join("/");
