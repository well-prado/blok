import { describe, expect, it } from "vitest";
import { clampGrid, gridStyle, readingOrder, resolveOverlaps } from "./layout";
import { interpolate, variableQuery } from "./variables";
import { promDuration, refreshMs, resolveTime, stepFor } from "./timeRange";

describe("grid layout", () => {
	it("clamps a position into 24 columns", () => {
		expect(clampGrid({ x: 20, y: -1, w: 30, h: 0 })).toEqual({ x: 0, y: 0, w: 24, h: 1 });
		expect(clampGrid({ x: 20, y: 2, w: 8, h: 4 })).toEqual({ x: 16, y: 2, w: 8, h: 4 });
		expect(clampGrid(undefined)).toEqual({ x: 0, y: 0, w: 12, h: 8 });
	});

	it("pushes overlapping panels down, keeping input order", () => {
		const grids = resolveOverlaps([{ x: 0, y: 0, w: 12, h: 4 }, { x: 6, y: 2, w: 30, h: 2 }, undefined]);
		expect(grids).toEqual([
			{ x: 0, y: 0, w: 12, h: 4 },
			{ x: 0, y: 12, w: 24, h: 2 },
			{ x: 0, y: 4, w: 12, h: 8 },
		]);
	});

	it("leaves a layout without overlaps alone", () => {
		const layout = [
			{ x: 0, y: 0, w: 12, h: 8 },
			{ x: 12, y: 0, w: 12, h: 8 },
			{ x: 0, y: 8, w: 24, h: 4 },
		];
		expect(resolveOverlaps(layout)).toEqual(layout);
	});

	it("places a panel on the CSS grid and reads panels top to bottom", () => {
		expect(gridStyle({ x: 4, y: 0, w: 4, h: 4 })).toEqual({ gridColumn: "5 / span 4", gridRow: "1 / span 4" });
		const panels = [
			{ id: 2, grid: { x: 12, y: 0, w: 12, h: 8 } },
			{ id: 3, grid: { x: 0, y: 8, w: 12, h: 8 } },
			{ id: 1, grid: { x: 0, y: 0, w: 12, h: 8 } },
		];
		expect(readingOrder(panels).map((p) => p.id)).toEqual([1, 2, 3]);
	});
});

describe("time and variables", () => {
	it("resolves relative times, steps and refresh", () => {
		expect(resolveTime("now-1h", 10_000)).toBe(6_400);
		expect(resolveTime("now", 10_000)).toBe(10_000);
		expect(resolveTime("2026-01-01T00:00:00Z", 0)).toBe(1_767_225_600);
		expect(stepFor(0, 3600)).toBe(15);
		expect(stepFor(0, 86_400)).toBe(600);
		expect(promDuration(300)).toBe("5m");
		expect(promDuration(45)).toBe("45s");
		expect(refreshMs("10s")).toBe(10_000);
		expect(refreshMs("off")).toBe(false);
		expect(refreshMs(undefined)).toBe(false);
	});

	it("fills variables and built-in intervals into a query", () => {
		const builtins = { step: "15s", rateInterval: "1m", range: "1h" };
		const values = { instance: ["a:9100", "b:9100"], mode: ["user"], all: ["$__all"] };
		expect(
			interpolate('rate(x{instance=~"$instance", mode="${mode}", m="[[mode]]", z=~"$all"}[$__rate_interval]) / $__interval', values, builtins),
		).toBe('rate(x{instance=~"(a:9100|b:9100)", mode="user", m="user", z=~".*"}[1m]) / 15s');
		expect(interpolate("$modes", { mode: ["user"] }, builtins)).toBe("$modes");
	});

	it("turns label_values into a supported query", () => {
		expect(variableQuery({ name: "i", type: "query", query: "label_values(node_uname_info, instance)" })).toEqual({
			expr: "sum by (instance) (node_uname_info)",
			label: "instance",
		});
		expect(variableQuery({ name: "i", type: "query", query: "label_values(job)" })).toBeNull();
		expect(variableQuery({ name: "i", type: "query", query: "up" })).toEqual({ expr: "up", label: null });
	});
});
