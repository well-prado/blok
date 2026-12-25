import { describe, expect, it } from "vitest";
import { logCount, nameByValue } from "./logSeries";
import { toSeries } from "./promSeries";
import type { DashboardPanel } from "./types";

const range = { start: 0, end: 86_400, step: 600 };
const panel = (p: Partial<DashboardPanel>): DashboardPanel => ({
	id: 1,
	title: "Errors per hour",
	type: "timeseries",
	grid: { x: 0, y: 0, w: 12, h: 8 },
	...p,
});

describe("panels that count log lines", () => {
	it("asks for a point per `every`, or per step of the range", () => {
		const options = { source: "logs", by: "app", level: "error", every: "1h" } as const;
		expect(logCount(panel({ options }), "card", range)).toMatchObject({ q: "card", by: "app", level: "error", step: 3600, end: 86_400 });
		expect(logCount(panel({ options: { source: "logs" } }), "", range).step).toBe(600);
	});

	it("asks for one value over the range when it draws no lines", () => {
		expect(logCount(panel({ type: "stat", options: { source: "logs", every: "1h" } }), "", range).step).toBeUndefined();
	});

	it("names each series by its value", () => {
		const data = {
			resultType: "vector" as const,
			result: [
				{ metric: { level: "error" }, value: [10, "3"] as [number, string] },
				{ metric: {} as Record<string, string>, value: [10, "1"] as [number, string] },
			],
		};
		expect(nameByValue(toSeries(data), "level").map((s) => s.name)).toEqual(["error", "no level"]);
		expect(nameByValue(toSeries(data), undefined)[0]?.name).toBe("lines");
	});
});
