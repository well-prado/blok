import { describe, expect, it } from "vitest";
import { formatValue, gaugeRange, resolveColor, thresholdColor } from "./format";

describe("formatValue", () => {
	it.each([
		[1234, "short", undefined, "1.23K"],
		[0.5, "percentunit", undefined, "50%"],
		[12.345, "percent", 1, "12.3%"],
		[250, "ms", undefined, "250 ms"],
		[1500, "ms", undefined, "1.5 s"],
		[0.002, "s", undefined, "2 ms"],
		[90, "s", 0, "2 min"],
		[2048, "bytes", undefined, "2 KiB"],
		[3, "reqps", undefined, "3 req/s"],
		[7, "none", 2, "7.00"],
		[7, "widgets", undefined, "7 widgets"],
		[3, undefined, undefined, "3"],
	])("%s in %s (decimals %s) is %s", (value, unit, decimals, want) => {
		expect(formatValue(value, unit, decimals)).toBe(want);
	});

	it("says No data for a missing value", () => {
		expect(formatValue(null, "ms")).toBe("No data");
		expect(formatValue(Number.NaN)).toBe("No data");
	});
});

describe("thresholds", () => {
	const steps = [
		{ value: 90, color: "dark-red" },
		{ value: null, color: "green" },
		{ value: 70, color: "#EAB839" },
	];

	it("picks the highest step at or below the value, in any order", () => {
		expect(thresholdColor(10, steps)).toBe(resolveColor("green"));
		expect(thresholdColor(70, steps)).toBe("#EAB839");
		expect(thresholdColor(95, steps)).toBe(resolveColor("red"));
		expect(thresholdColor(null, steps)).toBe(resolveColor("green"));
		expect(thresholdColor(5, undefined)).toBeUndefined();
	});

	it("maps Grafana color names and keeps CSS colors", () => {
		expect(resolveColor("semi-dark-green")).toBe(resolveColor("green"));
		expect(resolveColor("rgba(1, 2, 3, 0.5)")).toBe("rgba(1, 2, 3, 0.5)");
	});

	it("sizes a gauge by min/max, unit, then thresholds", () => {
		expect(gaugeRange(5, { min: 1, max: 9 })).toEqual([1, 9]);
		expect(gaugeRange(0.3, { unit: "percentunit" })).toEqual([0, 1]);
		expect(gaugeRange(30, { unit: "percent" })).toEqual([0, 100]);
		expect(gaugeRange(30, { thresholds: steps })).toEqual([0, 108]);
		expect(gaugeRange(null, {})).toEqual([0, 1]);
	});
});
