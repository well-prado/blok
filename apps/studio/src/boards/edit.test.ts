import { describe, expect, it } from "vitest";
import type { AlertView } from "@/api/observe";
import type { DashboardPanel, PanelType } from "@/lib/dashboard/types";
import { fileName, flow, move, put, read, remove } from "./arrange";
import { MEASURES, type Measure, query, readQuery } from "./measures";
import { type RuleFile, WATCHES, type Watch, alertName, linesOf, makeRule, readRule, targetsOf, whenOf, withRule } from "./rules";

const tile = (id: number, x: number, y: number, w: number, h = 8): DashboardPanel => ({ id, title: `${id}`, type: "stat", grid: { x, y, w, h } });
const at = (tiles: DashboardPanel[]) => tiles.map(({ id, grid }) => [id, grid.x, grid.y, grid.w]);

describe("the tiles of a panel", () => {
	const two = [tile(1, 0, 0, 12), tile(2, 12, 0, 12), tile(3, 0, 8, 24)];
	it("are read as they are drawn", () => expect(at(read([tile(2, 12, 0, 12), tile(1, 0, 0, 12), tile(3, 0, 0, 6)]))).toEqual([[1, 0, 0, 12], [2, 12, 0, 12], [3, 0, 8, 6]]));
	it("flow like words", () => expect(at(flow([tile(1, 0, 0, 12), tile(2, 0, 9, 8), tile(3, 0, 20, 8)]))).toEqual([[1, 0, 0, 12], [2, 12, 0, 8], [3, 0, 8, 8]]));
	it("change places", () => expect(at(move(two, 1, -1))).toEqual([[2, 0, 0, 12], [1, 12, 0, 12], [3, 0, 8, 24]]));
	it("go up when one leaves", () => expect(at(remove([tile(1, 0, 0, 24), tile(2, 0, 8, 12), tile(3, 12, 8, 12)], 1))).toEqual([[2, 0, 0, 12], [3, 12, 0, 12]]));
	it("take a new one beside the last, or under it", () => {
		expect(at(put([tile(1, 0, 0, 12)], tile(2, 0, 0, 12)))).toEqual([[1, 0, 0, 12], [2, 12, 0, 12]]);
		expect(at(put(two, tile(4, 0, 0, 6)))[3]).toEqual([4, 0, 16, 6]);
	});
	it("move only when a width changed", () => {
		const apart = [tile(1, 6, 0, 6), tile(2, 12, 0, 12)];
		expect(at(put(apart, { ...tile(1, 6, 0, 6), title: "x" }))).toEqual(at(apart));
		expect(at(put(apart, tile(1, 6, 0, 24)))).toEqual([[1, 0, 0, 24], [2, 0, 8, 12]]);
	});
	it("live in a file with the panel's name", () => expect([fileName("Vendas do Mês!"), fileName("  ")]).toEqual(["vendas-do-mes", ""]));
});

it("reads back every query it writes", () => {
	for (const type of ["timeseries", "stat", "bar"] as PanelType[]) {
		for (const measure of Object.keys(MEASURES) as Measure[]) {
			for (const by of MEASURES[measure].by) {
				for (const workflow of ["", "$workflow", "workflows/a@1"]) expect(readQuery(query({ measure, workflow, by }, type).expr, type)).toEqual({ measure, workflow, by });
			}
		}
	}
	expect(readQuery("up", "stat")).toBeUndefined();
});

describe("the rules of alerts", () => {
	const mail = { via: "mail" as const, to: "a@b.co" };
	const file: RuleFile = { defaults: { notify: [mail] }, groups: [{ name: "runs", rules: [{ alert: "BlokWorkflowErrorRate", expr: "a / b > 0.02 and c >= 3", for: "5m" }] }] };
	it("are read back as they were asked", () => {
		for (const watch of Object.keys(WATCHES) as Watch[]) {
			for (const workflow of ["", "workflows/a@1"]) expect(readRule(makeRule({ watch, workflow, limit: 2.5 }, "5m", undefined, "X").expr)).toEqual({ watch, workflow, limit: 2.5 });
		}
		expect(readRule("a / b > 0.02 and c >= 3")).toBeUndefined();
	});
	it("say when they tell", () => {
		const said = (alert: string, expr: string, span?: string) => whenOf({ alert, expr, for: span });
		expect(whenOf(file.groups[0]?.rules[0] as never)).toBe("mais de 2%, por 5 min");
		expect([said("BlokJournalDown", "blok_journal_up == 0", "1m"), said("X", "absent(up)"), said("X", makeRule({ watch: "time", workflow: "", limit: 2 }, "0", undefined, "X").expr, "0")]).toEqual(["não responde, por 1 min", "sua conta", "mais de 2 s"]);
	});
	it("come after what is wrong now, with who is told", () => {
		const alert = { rule: "runs/BlokWorkflowErrorRate", status: "firing", labels: { alertname: "BlokWorkflowErrorRate" }, annotations: {}, value: 1, activeAt: 0, silencedBy: [] } as AlertView;
		const added = withRule(file, undefined, makeRule({ watch: "stuck", workflow: "", limit: 0 }, "0", [], "Presas"));
		expect(linesOf(added, [alert]).map((line) => [line.rule?.alert, line.alert?.status, line.notify.length, line.at])).toEqual([
			["BlokWorkflowErrorRate", "firing", 1, [0, 0]],
			["Presas", undefined, 0, [1, 0]],
		]);
		expect(targetsOf(added)).toEqual([mail]);
		expect(withRule(added, [1, 0], undefined)).toEqual(file);
	});
	it("have a name of their own", () => expect([alertName("Muitas falhas", "workflows/pedidos/criar@1", []), alertName("Lento", "", ["Lento"])]).toEqual(["MuitasFalhasPedidosCriar", "Lento2"]));
});
