import { describe, expect, it } from "vitest";
import { type TraceViewSpan, buildTraceTree, countTraceSpans, traceLeavesRun } from "./spanTree";

const span = (
	spanId: string,
	parentSpanId: string | undefined,
	startMs: number,
	extra: Partial<TraceViewSpan> = {},
): TraceViewSpan => ({
	spanId,
	parentSpanId,
	name: spanId,
	kind: "step",
	external: false,
	startMs,
	durationMs: 1,
	ok: true,
	...extra,
});

const shape = (nodes: ReturnType<typeof buildTraceTree>): unknown =>
	nodes.map((n) => (n.children.length ? { [n.span.name]: shape(n.children) } : n.span.name));

describe("buildTraceTree", () => {
	it("puts an outside span under the BLOK run that called it and the run it called under it", () => {
		// As the API sends them: run A and its step, run B and its step, then the outside spans.
		const tree = buildTraceTree([
			span("a", undefined, 0, { kind: "run", runId: "run_a" }),
			span("a-hop", "a", 1, { runId: "run_a" }),
			span("b", "out", 3, { kind: "run", runId: "run_b" }),
			span("b-ping", "b", 4, { runId: "run_b" }),
			span("out", "a", 2, { kind: "external", external: true, service: "inventory" }),
			span("out-db", "out", 2.5, { kind: "external", external: true, service: "inventory" }),
		]);
		expect(shape(tree)).toEqual([{ a: ["a-hop", { out: ["out-db", { b: ["b-ping"] }] }] }]);
		expect(countTraceSpans(tree)).toBe(6);
	});

	it("keeps spans whose parent it never saw at the top, in start order", () => {
		const tree = buildTraceTree([
			span("late", "gone", 5),
			span("early", "caller-span", 1),
			span("child", "early", 2),
		]);
		expect(shape(tree)).toEqual([{ early: ["child"] }, "late"]);
	});

	it("keeps the first copy of a span id and never loses a span to a cycle", () => {
		const tree = buildTraceTree([
			span("x", "y", 1),
			span("y", "x", 2),
			span("x", undefined, 9, { name: "dup" }),
		]);
		expect(countTraceSpans(tree)).toBe(2);
		expect(tree.map((n) => n.span.name)).not.toContain("dup");
	});
});

describe("traceLeavesRun", () => {
	it("is true with an outside span or a second run, false for one run alone", () => {
		const own = [span("a", undefined, 0, { kind: "run", runId: "r1" }), span("s", "a", 1, { runId: "r1" })];
		expect(traceLeavesRun({ traceId: "t", spans: own })).toBe(false);
		expect(traceLeavesRun(null)).toBe(false);
		expect(traceLeavesRun({ traceId: "t", spans: [...own, span("o", "a", 1, { external: true, kind: "external" })] })).toBe(true);
		expect(traceLeavesRun({ traceId: "t", spans: [...own, span("b", "a", 2, { kind: "run", runId: "r2" })] })).toBe(true);
	});
});
