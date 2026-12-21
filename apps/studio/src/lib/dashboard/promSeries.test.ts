import { describe, expect, it } from "vitest";
import { lastValues, legendName, toRows, toSeries, toTable } from "./promSeries";

describe("toSeries", () => {
	it("turns a matrix into named series and drops NaN samples", () => {
		const series = toSeries(
			{
				resultType: "matrix",
				result: [
					{ metric: { workflow: "pay", status: "ok" }, values: [[10, "1"], [25, "NaN"], [40, "2.5"]] },
					{ metric: { workflow: "pay", status: "error" }, values: [[10, "0"]] },
				],
			},
			"{{workflow}} {{status}}",
		);
		expect(series.map((s) => s.name)).toEqual(["pay ok", "pay error"]);
		expect(series[0]?.points).toEqual([
			[10, 1],
			[40, 2.5],
		]);
	});

	it("reads vectors and scalars as one point", () => {
		expect(toSeries({ resultType: "vector", result: [{ metric: { __name__: "up", job: "gw" }, value: [5, "1"] }] })).toEqual([
			{ name: 'up{job="gw"}', labels: { __name__: "up", job: "gw" }, points: [[5, 1]] },
		]);
		expect(toSeries({ resultType: "scalar", result: [5, "7"] })[0]?.points).toEqual([[5, 7]]);
		expect(toSeries(undefined)).toEqual([]);
	});

	it("names a series like Prometheus without a legend, and __auto is no legend", () => {
		expect(legendName({ b: "2", a: "1" })).toBe('{a="1", b="2"}');
		expect(legendName({ __name__: "x" }, "__auto")).toBe("x");
		expect(legendName({}, "")).toBe("value");
		expect(legendName({ code: "500" }, "{{ code }} / {{missing}}")).toBe("500 / ");
	});
});

describe("rows, last values and tables", () => {
	const series = toSeries({
		resultType: "matrix",
		result: [
			{ metric: { a: "x" }, values: [[20, "2"], [10, "1"]] },
			{ metric: { a: "y", b: "z" }, values: [[20, "5"]] },
		],
	});

	it("merges series by timestamp, sorted, leaving gaps", () => {
		const { rows, keys } = toRows(series);
		expect(keys).toEqual(["s0", "s1"]);
		expect(rows).toEqual([
			{ t: 10, s0: 1 },
			{ t: 20, s0: 2, s1: 5 },
		]);
	});

	it("takes each series' last sample", () => {
		expect(lastValues(series)).toEqual([
			{ name: '{a="x"}', value: 1 },
			{ name: '{a="y", b="z"}', value: 5 },
		]);
	});

	it("tabulates labels and the value", () => {
		expect(toTable(series)).toEqual({
			columns: ["a", "b", "Value"],
			rows: [
				{ a: "x", b: "", Value: 1 },
				{ a: "y", b: "z", Value: 5 },
			],
		});
	});
});
