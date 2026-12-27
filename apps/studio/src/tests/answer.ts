import type { Definition, RunDetail } from "@/api/types";
import { REDACTED } from "@/lib/format";

/** A part of an answer that a test may hold the route to. */
export interface Said {
	/** `null`: the whole answer, when it is no object. */
	name: string | null;
	value: unknown;
	/** What of it is the same each time; absent when nothing is. */
	same?: unknown;
}

const isObject = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

const NAMES = /^(id|uuid|token|now|hora|data|criado|atualizado|created|updated|timestamp)$|([a-z]I[dD]|_id|[a-z]At|_at|[a-z]Em|_em|Token|_token|Ms|_ms)$/;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const MOMENT = /^\d{4}-\d\d-\d\d[T ]\d\d:\d\d/;

const changes = (name: string, value: unknown) => value === REDACTED || (typeof value === "string" && (UUID.test(value) || MOMENT.test(value))) || (NAMES.test(name) && value !== null && typeof value !== "boolean" && typeof value !== "object");

/** The value without what is new in each run; `undefined` when that is all of it. */
export function sameOf(value: unknown, name = ""): unknown {
	if (changes(name, value)) return undefined;
	if (Array.isArray(value)) {
		const kept = value.map((one) => sameOf(one));
		return kept.some((one) => one === undefined) ? undefined : kept;
	}
	if (!isObject(value)) return value;
	const kept = Object.entries(value).flatMap(([key, one]) => {
		const same = sameOf(one, key);
		return same === undefined ? [] : [[key, same] as const];
	});
	return kept.length || !Object.keys(value).length ? Object.fromEntries(kept) : undefined;
}

/** What the caller of a run got: its status, and the parts of its body. Nothing when the run does not say. */
export function answerOf(run: RunDetail | null, definition: Definition | undefined): { status?: number; said: Said[] } {
	if (run?.run.status !== "completed" || !run.run.output.kept) return { said: [] };
	const output = run.run.output.value;
	const own = isObject(output) && isObject(output.$http) ? output.$http : null;
	const response = (definition?.response ?? {}) as Record<string, unknown>;
	const http = (definition?.trigger.http ?? {}) as { status?: number };
	const elsewhere = ["status", "redirect", "location"].some((key) => response[key] !== undefined);
	const status = typeof own?.status === "number" ? own.status : elsewhere ? undefined : (http.status ?? 200);
	const body = own ? own.body : output;
	if (elsewhere || response.page !== undefined || body === undefined || body === null) return { status, said: [] };
	if (!isObject(body)) return { status, said: [{ name: null, value: body, same: sameOf(body) }] };
	return { status, said: Object.entries(body).map(([name, value]) => ({ name, value, same: sameOf(value, name) })) };
}

/** What the test expects, of the parts a person left on. */
export function expectOf(status: number | undefined, said: Said[]): { status?: number; body?: unknown } {
	const whole = said.find((one) => one.name === null);
	const value = (one: Said) => (one.same === undefined ? one.value : one.same);
	return {
		...(status ? { status } : {}),
		...(whole ? { body: value(whole) } : said.length ? { body: Object.fromEntries(said.map((one) => [one.name, value(one)])) } : {}),
	};
}
