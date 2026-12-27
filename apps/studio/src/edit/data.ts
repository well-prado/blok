import { useQueries } from "@tanstack/react-query";
import { useMemo } from "react";
import type { Definition, RunDetail } from "@/api/types";
import { stepName } from "@/lib/names";
import type { DataGroup } from "./DataInput";
import { edits } from "./api";
import { type Written, before, entryAt, entryOf } from "./change";
import { pathsIn, shapeOf } from "./values";

const HIDDEN = new Set(["cookies", "headers", "method"]);

/** The data a block may read: what the request brought, and what the blocks before it returned. */
export function useData(definition: Definition | null, at: string | null, run: RunDetail | null, typed: { body: unknown } | null = null): DataGroup[] {
	const earlier = useMemo(() => {
		if (!definition || !at) return [];
		return at.startsWith("start:") ? before(definition, "/nowhere") : before(definition, at);
	}, [definition, at]);
	const nodes = [...new Set(earlier.map((entry) => entry.node).filter((node): node is string => typeof node === "string" && !node.startsWith("workflows/")))];
	const contracts = useQueries({ queries: nodes.map((node) => edits.node(node)) });
	const loaded = contracts.map((one) => one.data?.contract.output);
	const ready = loaded.filter(Boolean).length;
	// biome-ignore lint/correctness/useExhaustiveDependencies: `ready` stands for the contracts
	return useMemo(() => {
		if (!definition || !at) return [];
		const groups: DataGroup[] = [];
		const own = at.startsWith("start:") ? undefined : entryAt(definition, entryOf(at));
		if (own?.each) groups.push({ name: "Cada item", data: [{ path: "item", sample: undefined }] });
		for (const entry of earlier.toReversed()) {
			const name = entry.name as string;
			const step = run?.steps.find((one) => stepName(one.path) === name && one.output.kept);
			const isWait = "wait" in entry;
			const value = step?.output.value ?? (isWait ? { payload: undefined } : shapeOf(loaded[nodes.indexOf(String(entry.node))]));
			const data = pathsIn(value, name).filter((one) => one.path !== name || typeof value !== "object" || value === undefined);
			groups.push({ name, data: data.length ? data : [{ path: name, sample: undefined }] });
		}
		const input = run?.run.input.kept ? (run.run.input.value as Written | null) : null;
		const http = (definition.trigger?.http ?? {}) as Written;
		const request = typed ? typed : input ? Object.fromEntries(Object.entries(input).filter(([key, value]) => !HIDDEN.has(key) && !(typeof value === "object" && value && !Object.keys(value).length))) : { body: shapeOf(http.body) };
		const data = pathsIn(request, "request").filter((one) => one.path !== "request");
		groups.push({ name: "pedido", data: data.length ? data : [{ path: "request.body", sample: undefined }] });
		if (((http.auth ?? {}) as Written).mode && ((http.auth ?? {}) as Written).mode !== "public") groups.push({ name: "quem chamou", data: [{ path: "auth.subject", sample: run?.run.subject ?? undefined }] });
		return groups;
	}, [definition, at, earlier, run, typed, ready]);
}
