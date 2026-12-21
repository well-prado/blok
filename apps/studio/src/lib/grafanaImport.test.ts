import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { dashboardFileName, importGrafana } from "./grafanaImport";

/** Shared with blokctl's Rust importer (crates/blok-cli/src/commands/obs/grafana_import.rs). */
const FIXTURES = path.resolve(__dirname, "../../../../crates/blok-cli/tests/fixtures/grafana-import");
const read = (file: string) => JSON.parse(readFileSync(path.join(FIXTURES, file), "utf8"));

describe("importGrafana", () => {
	it.each(["blok-overview", "node-host", "legacy-rows"])("converts %s as blokctl does", (name) => {
		const want = read(`${name}.blok.json`);
		const got = importGrafana(read(`${name}.grafana.json`));
		expect(got.dashboard).toEqual(want.dashboard);
		expect(got.warnings).toEqual(want.warnings);
	});

	it("imports the BLOK overview with every panel and no warning", () => {
		const grafana = read("blok-overview.grafana.json");
		const { dashboard, warnings } = importGrafana(grafana);
		expect(warnings).toEqual([]);
		expect(dashboard.panels).toHaveLength(grafana.panels.length);
		expect(dashboard.panels.every((p) => (p.queries ?? []).length > 0)).toBe(true);
		const orphaned = dashboard.panels.find((p) => p.title === "Orphaned runs");
		expect(orphaned?.queries?.[0]?.expr).toBe("sum(blok_durable_runs_orphaned)");
		expect(orphaned?.noValue).toBe("0");
	});

	it("flattens a collapsed row and pushes what follows below its panels", () => {
		const { dashboard } = importGrafana(read("node-host.grafana.json"));
		const byTitle = Object.fromEntries(dashboard.panels.map((p) => [p.title, p]));
		expect(byTitle["Network received"]?.grid).toEqual({ x: 0, y: 14, w: 12, h: 7 });
		expect(byTitle.Filesystems?.grid.y).toBe(21);
		expect(dashboard.panels.some((p) => p.title === "Network (collapsed)")).toBe(false);
		expect(new Set(dashboard.panels.map((p) => p.id)).size).toBe(dashboard.panels.length);
	});

	it("maps panel types, keeps unknown ones as text placeholders and drops datasources", () => {
		const { dashboard, warnings } = importGrafana({
			panels: [
				{ type: "barchart", title: "a", datasource: { uid: "x" }, targets: [{ expr: "up", datasource: { uid: "x" } }] },
				{ type: "heatmap", title: "b", targets: [{ expr: "rate(x[$__rate_interval])" }] },
			],
		});
		expect(dashboard.title).toBe("Imported dashboard");
		expect(dashboard.panels.map((p) => p.type)).toEqual(["bar", "text"]);
		expect(JSON.stringify(dashboard)).not.toContain("datasource");
		expect(dashboard.panels[1]?.queries).toEqual([{ expr: "rate(x[5m])" }]);
		expect(warnings).toHaveLength(2);
		expect(warnings[0]).toContain("heatmap");
	});

	it("refuses what is not an object and names files in kebab case", () => {
		expect(() => importGrafana([1])).toThrow();
		expect(dashboardFileName("Blok 3 — gw / API")).toBe("blok-3-gw-api.json");
	});
});
