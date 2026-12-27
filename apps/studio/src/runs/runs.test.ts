import { describe, expect, it } from "vitest";
import type { RunRow } from "@/api/types";
import { rowsOf } from "./ComparePage";
import { type Spans, drawTrace } from "./TracePage";
import { chips, readSearch, starterOf, timesOf, toCsv, toQuery, together } from "./filters";

const row = (more: Partial<RunRow> = {}): RunRow => ({
	id: "run_1",
	workflow: "workflows/pedidos/pagar@1",
	status: "completed",
	durable: true,
	number: 7,
	startedAtMs: 0,
	endedAtMs: 10,
	durationMs: 10,
	error: null,
	errorCode: null,
	startedBy: "http",
	...more,
});

describe("the filters", () => {
	it("become what the API asks for", () => {
		expect(toQuery({ tab: "failed", last: 60, min: 1000, by: "cron" }, 7_200_500)).toMatchObject({ status: "failed,stuck", sinceMs: 3_600_000, minMs: 1000, startedBy: "cron" });
	});
	it("keep the same name for a whole minute", () => {
		expect(toQuery({ last: 60 }, 7_200_001)).toEqual(toQuery({ last: 60 }, 7_259_999));
	});
	it("take from the address only what they know", () => {
		expect(readSearch({ tab: "x", last: "60", min: "-1", by: "nobody", q: 42 })).toEqual({ last: 60, q: "42" });
	});
	it("say in words what is in use", () => {
		expect(chips({ workflow: "workflows/pedidos/pagar@2", last: 60, min: 60_000 }).map((one) => one.text)).toEqual(["pagar v2", "Última hora", "Mais de 1 min"]);
	});
});

describe("who started a run", () => {
	const info = { id: "w", name: "w", description: null, version: null, triggers: [{ kind: "http", of: "POST /pedidos" }] };
	it("is a person before a tag, and a tag before the route", () => {
		expect(starterOf(row({ subject: "ana", tags: { cliente: "1" } }), info)).toBe("ana");
		expect(starterOf(row({ tags: { cliente: "1" } }), info)).toBe("cliente 1");
		expect(starterOf(row(), info)).toBe("POST /pedidos");
		expect(starterOf(row({ startedBy: "rerun" }), info)).toBe("Rodada de novo");
		expect(starterOf(row({ startedBy: "rerun", tags: { "@batch": "batch_1" } }), info)).toBe("Rodada de novo");
	});
});

describe("the sheet", () => {
	it("runs no formula that came with a run", () => {
		expect(toCsv([row({ subject: '=HYPERLINK("x")' })])).toContain(`"'=HYPERLINK(""x"")"`);
	});
});

describe("two runs side by side", () => {
	const side = (state: "succeeded" | "failed" | "not_run", error?: string) => ({ state, attempts: 1, error });
	it("marks where they part, and leaves out what neither did", () => {
		const rows = rowsOf([
			{ path: "cliente", a: side("succeeded"), b: side("succeeded"), sameOutput: false, same: false },
			{ path: "pix", a: side("succeeded"), b: side("failed", "recusado"), sameOutput: null, same: false },
			{ path: "revisar", a: side("not_run"), b: null, sameOutput: null, same: false },
			{ path: "undo:pix:devolver", a: null, b: side("succeeded"), sameOutput: null, same: false },
		]);
		expect(rows.map((one) => [one.path, one.parts])).toEqual([
			["cliente", false],
			["pix", true],
		]);
	});
});

describe("the trace", () => {
	const spans: Spans = {
		spans: [
			{ recordedAtMs: 5, runId: "r", span: { path: "a", ms: 5, attempts: 1 } },
			{ recordedAtMs: 90, runId: "r", span: { path: "a", ms: 1, attempts: 0 } },
		],
		trace: {
			traceId: "t",
			spans: [
				{ spanId: "1", name: "workflows/pedidos/pagar@1", kind: "run", runId: "r", startMs: 0, durationMs: 10, ok: true },
				{ spanId: "2", parentSpanId: "1", name: "a", kind: "step", runId: "r", startMs: 0, durationMs: 5, ok: true },
				{ spanId: "3", parentSpanId: "1", name: "a", kind: "step", runId: "r", startMs: 89, durationMs: 1, ok: true },
				{ spanId: "4", parentSpanId: "2", name: "analisar", kind: "external", service: "antifraude", startMs: 1, durationMs: 99, ok: true },
				{ spanId: "5", parentSpanId: "5", name: "solto", kind: "external", service: "antifraude", startMs: 2, durationMs: 1, ok: false },
			],
		},
	};
	it("nests each span, and leaves out steps only read again", () => {
		const { rows, services } = drawTrace(spans, "loja");
		expect(rows.map((one) => [one.name, one.depth])).toEqual([
			["pagar", 0],
			["a", 1],
			["analisar", 2],
			["solto", 0],
		]);
		expect(services.map((one) => one.name)).toEqual(["loja", "antifraude"]);
		expect(rows[0]?.width).toBe(100);
	});
	it("draws nothing of a run with no trace", () => {
		expect(drawTrace({ spans: [], trace: null }, "loja").rows).toEqual([]);
	});
});

describe("the runs of schedules", () => {
	const joined = (times: number, more: Partial<RunRow> = {}, failed = 0) => ({ run: row({ id: "c1", startedBy: "cron", startedAtMs: 50, ...more }), window: "hour" as const, times, failed });
	const runs = [row({ id: "b", startedAtMs: 90 }), row({ id: "a", startedAtMs: 10 })];

	it("are one row, where the newest goes", () => {
		const all = together(runs, [joined(3600)], false);
		expect(all.map((one) => ("run" in one ? one.times : one.id))).toEqual(["b", 3600, "a"]);
		expect(together(runs, [joined(1)], false).map((one) => ("run" in one ? one.times : one.id))).toEqual(["b", "c1", "a"]);
		// It is older than the page: it comes with the next one.
		expect(together(runs, [joined(5, { startedAtMs: 5 })], true)).toEqual(runs);
	});

	it("say how many they were", () => {
		expect(timesOf(joined(3600))).toBe("3.600 vezes na última hora");
		expect(timesOf({ ...joined(8, {}, 2), window: "day" })).toBe("8 vezes hoje, 2 falharam");
	});
});
