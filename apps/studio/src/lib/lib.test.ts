import { describe, expect, it } from "vitest";
import type { RunRow, WorkflowInfo } from "@/api/types";
import { arrange, ties } from "@/map/arrange";
import { toRead } from "@/map/MapPage";
import { newsOf } from "@/shell/news";
import { ago, duration, left } from "./format";
import { split, tree } from "./names";
import { lookOf, schedule } from "./triggers";

const info = (id: string): WorkflowInfo => ({ id: `workflows/${id}@1`, name: id, description: null, version: null, triggers: [] });

describe("times", () => {
	it.each([
		[0.4, "< 1 ms"],
		[41, "41 ms"],
		[999.7, "1 s"],
		[1234, "1,2 s"],
		[135_000, "2 min 15 s"],
		[7_200_000, "2 h"],
		[172_800_000, "2 dias"],
	])("%d ms is %s", (ms, text) => expect(duration(ms)).toBe(text));
	it("says how long ago", () => {
		expect(ago(0, 5_000)).toBe("agora");
		expect(ago(0, 125_000)).toBe("2 min");
	});
	it("counts down", () => {
		expect(left(871_000)).toBe("14:31");
		expect(left(-5)).toBe("00:00");
	});
	it.each([
		["* * * * *", "cada minuto"],
		["*/5 * * * *", "cada 5 min"],
		["0 */3 * * *", "cada 3 h"],
		["5 18 * * *", "18:05"],
		["0 9 * * 1", "0 9 * * 1"],
	])("%s is %s", (cron, text) => expect(schedule(cron)).toBe(text));
});

describe("names", () => {
	it("tells a second version", () => {
		expect(split("workflows/pedidos/pagar@1")).toEqual({ folders: ["pedidos"], name: "pagar" });
		expect(split("workflows/pagar@2").name).toBe("pagar v2");
	});
	it("puts workflows in their folders", () => {
		const root = tree([info("b/x"), info("a/c/y"), info("a/z"), info("solto")]);
		expect(root.folders.map((one) => [one.name, one.total])).toEqual([
			["a", 2],
			["b", 1],
		]);
		expect(root.workflows).toHaveLength(1);
	});
	it("knows a start it never heard of", () => expect(lookOf({ kind: "satellite", of: { x: 1 } })).toMatchObject({ shape: "hex", short: "satellite" }));
});

describe("the news of a workflow", () => {
	const row = (workflow: string, status: RunRow["status"]) => ({ workflow, status }) as RunRow;
	it("is its last ended run, unless something is stuck", () => {
		const news = newsOf([row("a", "completed"), row("a", "failed"), row("b", "waiting"), row("b", "failed"), row("c", "completed")], [row("c", "stuck")]);
		expect(Object.fromEntries(news)).toEqual({ b: "failed", c: "stuck" });
	});
});

describe("the map", () => {
	const all = ["a/1", "a/2", "a/3", "b/1", "c/1", "c/2"].map(info);
	it("uses the columns that show it biggest", () => {
		expect(new Set(arrange(all, () => 200, 1300, 800).groups.map((one) => one.column)).size).toBe(2);
		expect(new Set(arrange(all, () => 200, 500, 2000).groups.map((one) => one.column)).size).toBe(1);
	});
	it("stays readable when there is too much of it", () => {
		const many = Array.from({ length: 200 }, (_, index) => info(`f${index % 20}/${index}`));
		expect(arrange(many, () => 300, 1300, 800).zoom).toBeGreaterThanOrEqual(0.62);
	});
	it("ties two workflows once, and none to itself or to what is not there", () => {
		const { groups } = arrange(all, () => 200, 1300, 800);
		const link = (from: string, to: string | null) => ({ kind: "call" as const, from: `workflows/${from}@1`, to: to && `workflows/${to}@1` });
		expect(ties([link("a/1", "b/1"), link("a/1", "b/1"), link("a/1", "a/1"), link("a/1", null), link("b/1", "a/2")], groups)).toHaveLength(2);
	});
	it("reads the blocks only of the workflows with a run to draw", () => {
		const drawn = all.map((one) => ({ ...one, shape: "bb" }));
		const run = (id: string, status: RunRow["status"]) => ({ workflow: `workflows/${id}@1`, status, path: [] }) as unknown as RunRow;
		expect(toRead(drawn, [], [])).toEqual([]);
		expect(toRead(drawn, [run("a/1", "running"), run("a/2", "completed"), run("b/1", "failed")], [run("c/1", "stuck")])).toEqual(["a/1", "b/1", "c/1"].map((id) => `workflows/${id}@1`));
	});
	it("copes with no workflow", () => expect(arrange([], () => 0, 100, 100).groups).toEqual([]));
});
