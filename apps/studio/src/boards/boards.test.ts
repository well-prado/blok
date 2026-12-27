import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/client";
import { type AlertView, type Silence, isOff, rangeOf, toSeries } from "@/api/observe";
import { curve, roof } from "@/ds";
import { shown } from "./AlertsPage";
import { titleOf } from "./rules";
import { barsOf } from "./LogsPage";
import { readBoardSearch, readLogSearch } from "./search";
import { change, filled, levelColor, nameOf, paint, ranked, unitText } from "./series";

describe("a metrics answer", () => {
	it("reads one value, many values and a plain number the same way", () => {
		expect(toSeries({ data: { resultType: "vector", result: [{ metric: { a: "1" }, value: [10, "2.5"] }] } })).toEqual([{ labels: { a: "1" }, points: [[10, 2.5]] }]);
		expect(toSeries({ data: { resultType: "scalar", result: [10, "3"] } })).toEqual([{ labels: {}, points: [[10, 3]] }]);
	});
	it("says from when there are numbers", () => {
		expect(toSeries({ sinceMs: 5, data: { resultType: "matrix", result: [{ metric: {}, values: [[1, "2"]] }] } })[0]?.since).toBe(5);
	});
	it("leaves out what is not a number", () => {
		expect(toSeries({ data: { resultType: "matrix", result: [{ metric: {}, values: [[1, "NaN"], [2, "4"]] }] } })[0]?.points).toEqual([[2, 4]]);
	});
	it("knows a store that is off from one that broke", () => {
		expect([404, 503, 500, 401].map((status) => isOff(new ApiError(status, "x", "x")))).toEqual([true, true, false, false]);
	});
	it("ends on a whole step", () => {
		const { start, end } = rangeOf({ seconds: 3600, step: 60 });
		expect(end % 60).toBe(0);
		expect(end - start).toBe(3600);
	});
});

describe("the lines", () => {
	const line = (name: string, labels: Record<string, string> = {}) => ({ name, labels, points: [] });
	it("keep their colour whatever their place is", () => {
		const colors = (names: string[]) => Object.fromEntries(paint(names.map((name) => line(name))).map((one) => [one.name, one.color]));
		expect(colors(["b", "a"])).toEqual(colors(["a", "b"]));
	});
	it("wear the colour of their state only when no other has it", () => {
		expect(paint([line("ok", { status: "ok" }), line("mal", { status: "error" })]).map((one) => one.color)).toEqual(["var(--c1)", "var(--red)"]);
		const two = paint([line("a ok", { status: "ok" }), line("b ok", { status: "ok" })]).map((one) => one.color);
		expect(new Set(two).size).toBe(2);
	});
	it("go quiet past the fourth", () => {
		expect(paint(["a", "b", "c", "d", "e"].map((name) => line(name))).at(-1)?.color).toBe("var(--port)");
	});
	it("are named by their legend or their labels, a workflow by its name", () => {
		expect(nameOf({ workflow: "workflows/pedidos/pagar@1", status: "ok" }, "{{workflow}} {{ status }}")).toBe("pagar ok");
		expect(nameOf({ __name__: "up", workflow: "workflows/pedidos/pagar@2" })).toBe("pagar v2");
		expect(nameOf({})).toBe("tudo");
	});
	it("say zero where nothing was counted", () => {
		expect(filled([[120, 5]], { seconds: 180, step: 60 }, 180)).toEqual([
			[0, 0],
			[60, 0],
			[120, 5],
			[180, 0],
		]);
	});
	it("never go past a point", () => {
		expect(curve([[0, 10], [10, 10], [20, 0]])).toBe("M0.0 10.0C3.3 10.0 6.7 10.0 10.0 10.0C13.3 10.0 16.7 3.3 20.0 0.0");
		expect(curve([])).toBe("");
	});
	it("fit under a round number", () => {
		expect([0, 0.17, 7, 32, 561, 1000].map(roof)).toEqual([1, 0.2, 8, 40, 600, 1000]);
	});
});

describe("the numbers", () => {
	it("come with their unit", () => {
		expect([unitText(0.994, "percentunit"), unitText(41, "ms"), unitText(1.2, "s"), unitText(1536, "bytes"), unitText(0.29, "reqps"), unitText(3, "pedidos"), unitText(Number.NaN)]).toEqual([
			"99,4%",
			"41 ms",
			"1,2 s",
			"1,5 KB",
			"0,29/s",
			"3 pedidos",
			"sem valor",
		]);
		expect(unitText(2, undefined, 1)).toBe("2,0");
	});
	it("take the colour of the highest step they reach", () => {
		const steps = [
			{ value: null, color: "green" },
			{ value: 0.05, color: "dark-red" },
		];
		expect([levelColor(0.01, steps), levelColor(0.05, steps), levelColor(1, undefined)]).toEqual(["var(--gtxt)", "var(--rtxt)", undefined]);
	});
	it("compare with before only when there was a before", () => {
		expect([change(112, 100), change(88, 100), change(100, 100), change(5, undefined), change(5, 0)]).toEqual(["+12%", "-12%", "igual", undefined, undefined]);
	});
	it("rank the biggest first and drop the empty", () => {
		const of = (name: string, value: number) => ({ labels: { name }, points: [[0, value]] as [number, number][] });
		expect(ranked([of("a", 1), of("b", 0), of("c", 9)]).map((one) => one.labels.name)).toEqual(["c", "a"]);
	});
});

it("counts the lines of each stretch and its errors", () => {
	const bars = barsOf(
		[
			{ labels: { level: "info" }, points: [[60, 3], [120, 1]] },
			{ labels: { level: "error" }, points: [[120, 2]] },
		],
		0,
		120,
		60,
	);
	expect(bars).toEqual([
		{ at: 0, value: 3, bad: 0 },
		{ at: 60, value: 3, bad: 2 },
	]);
});

it("takes from the address only what it knows", () => {
	expect(readBoardSearch({ board: "vendas", last: "60", pick: { w: "a", x: 1 } })).toEqual({ board: "vendas", last: 60, pick: { w: "a" } });
	expect(readBoardSearch({ last: 7 })).toEqual({});
	expect(readLogSearch({ q: 42, bad: "yes", live: true })).toEqual({ q: "42", live: true });
});

it("keeps a silence in sight until it ends", () => {
	const alert = { rule: "runs/A", status: "pending", labels: { alertname: "A" }, silencedBy: [], activeAt: 1 } as unknown as AlertView;
	const silence = (id: string, name: string, state = "active") => ({ id, state, matchers: [{ name: "alertname", value: name }], endsAt: 9 }) as Silence;
	expect(shown([alert], []).map((one) => one.status)).toEqual(["pending"]);
	expect(shown([alert], [silence("s1", "A"), silence("s2", "B"), silence("s3", "C", "expired")]).map((one) => [one.status, one.silencedBy[0]])).toEqual([
		["silenced", "s1"],
		["silenced", "s2"],
	]);
	expect(shown([{ ...alert, status: "silenced", silencedBy: ["s1"] }], [silence("s1", "A")])).toHaveLength(1);
});

it("names an alert for a person", () => {
	expect([titleOf("BlokWorkflowErrorRate"), titleOf("PixLento"), titleOf("X", { title: "Meu" })]).toEqual(["Muitas falhas", "Pix Lento", "Meu"]);
});
