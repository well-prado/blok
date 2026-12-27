import type { Definition } from "@/api/types";
import type { NodeDetail } from "./api";
import { type Written, change, isRecord, walk } from "./change";

export type Contract = NodeDetail["contract"];

/** Errors that say the same in every node, when nobody knows its contract. */
const COMMON: Record<string, number> = {
	invalid_input: 400, unauthorized: 401, invalid_signature: 401, forbidden: 403, not_found: 404, conflict: 409, rate_limited: 429, quota_exceeded: 429, timeout: 504, upstream_unavailable: 503,
};

/** What a service refuses to the app, and not to who called the route. */
const OF_THE_APP = new Set(["unauthorized", "forbidden", "provider_rejected", "maybe_sent"]);

const list = (value: unknown): unknown[] => (Array.isArray(value) ? value : []);

/** The status an error starts with, as `blokctl new workflow` gives it (`status_of` in scaffold_workflow.rs). */
export function statusOf(code: string, contract?: Contract): number {
	if (!contract) return COMMON[code] ?? 502;
	const isOutside = isRecord(contract.connections) && Object.keys(contract.connections).length > 0;
	const isPassing = list(contract.retryable).includes(code);
	if (isOutside && OF_THE_APP.has(code)) return 502;
	if (isOutside && (code === "rate_limited" || code === "quota_exceeded")) return 503;
	if (code === "http_refused" || code === "http_lost") return 502;
	return COMMON[code] ?? (isPassing ? 503 : code.endsWith("_not_found") ? 404 : 422);
}

/** Gives a route's trigger a status for each error the entry just put in it can end with. The ones already there stay. */
export function withStatuses(definition: Definition, entry: Written, contract?: Contract): Definition {
	const http = definition.trigger?.http;
	if (!isRecord(http)) return definition;
	const inputs = isRecord(entry.inputs) ? entry.inputs : {};
	const only = isRecord(contract?.errorInputs) ? contract.errorInputs : {};
	// An error only some inputs raise waits for one of them.
	const codes = list(contract?.errors).filter((code): code is string => typeof code === "string" && !(code in only && !list(only[code]).some((name) => String(name) in inputs)));
	const fresh: Record<string, number> = Object.fromEntries(codes.map((code) => [code, statusOf(code, contract)]));
	if (typeof entry.fail === "string") fresh[entry.fail] = 409;
	const here = isRecord(http.errors) ? http.errors : {};
	if (Object.keys(fresh).every((code) => code in here)) return definition;
	return change(definition, (copy) => {
		(copy.trigger.http as Written).errors = { ...fresh, ...here };
	});
}

/** The node of the step with this name. */
export function nodeOf(definition: Definition, step: string | null): string | undefined {
	let node: unknown;
	walk(definition.steps, (entry) => {
		if (entry.name === step) node = entry.node;
	});
	return typeof node === "string" ? node : undefined;
}
