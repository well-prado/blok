import { describe, expect, it } from "vitest";
import { order, run, step } from "@/test/order";
import { buildGraph } from "./graph";
import { cut, layout } from "./layout";
import { lookAt, playOf, recordsOf, wireAt } from "./play";
import { ofValue } from "./preview";
import { drawRun, shapeOf } from "./silhouette";

const graph = buildGraph(order);
const named = (name: string) => {
	const block = [...graph.blocks.values()].find((one) => one.name === name);
	if (!block) throw new Error(`no block ${name}`);
	return block;
};
const placed = layout(graph, (block) => (block.kind === "decision" ? { w: 84, h: 84 } : { w: 200, h: 100 }));
const box = (name: string) => {
	const found = placed.boxes.get(named(name).id);
	if (!found) throw new Error(`no box ${name}`);
	return found;
};
const sold = [step("cliente", 0, 5), step("c1:t0:pedido", 10, 5), step("c1:t0:saldo", 20, 5)];

describe("the graph", () => {
	it("has every block, the ones of a transaction too", () => {
		expect([...graph.blocks.values()].map((block) => block.name)).toEqual(expect.arrayContaining(["cliente", "pedido", "saldo", "pix", "pago", "recibo", "revisar"]));
	});
	it("knows which blocks a field reads", () => {
		expect(named("recibo").reads).toEqual([named("cliente").id]);
		expect(named("cliente").reads).toEqual(["start:0"]);
	});
	it("writes the same step paths as the engine", () => {
		expect(named("pedido").path).toBe("c1:t0:pedido");
		expect(named("pago").path).toBe("c1:pago");
	});
});

describe("the layout", () => {
	it("goes to the right and puts the other branch below", () => {
		expect(box("pix").x).toBeGreaterThan(box("cliente").x);
		expect(box("revisar").y).toBeGreaterThan(box("pix").y + box("pix").h);
	});
	it("lays no block over another", () => {
		const all = [...placed.boxes.values()];
		for (const [index, a] of all.entries()) {
			for (const b of all.slice(index + 1)) {
				expect(a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y).toBe(true);
			}
		}
	});
	it("cuts a line by its length", () => {
		expect(cut([[0, 0], [10, 0], [100, 0]], 0, 0.5).at(-1)).toEqual([50, 0]);
	});
});

describe("the film of a run", () => {
	const film = (detail: ReturnType<typeof run>, now?: number) => playOf(graph, placed.wires, detail, now);

	it("lights what ran, in order, and leaves the other branch", () => {
		const play = film(run("completed", [...sold, step("c1:pix", 30, 700), step("c1:pago", 0, 0, { kind: "wait", startedAtMs: undefined, durationMs: undefined, output: { kept: true, value: { at: 1800 } } }), step("c1:recibo", 810, 50)]));
		expect(lookAt(play, named("pix").id, play.end).look).toBe("done");
		expect(lookAt(play, named("pago").id, play.end).look).toBe("done");
		expect(lookAt(play, named("revisar").id, play.end).look).toBe("skip");
		expect(lookAt(play, named("pix").id, 0).look).toBe("pend");
		const starts = ["cliente", "pedido", "saldo", "pix", "pago", "recibo"].map((name) => play.tracks.get(named(name).id)?.start ?? Number.NaN);
		expect(starts).toEqual(starts.toSorted((a, b) => a - b));
	});
	it("a wait of two days does not make a film of two days", () => {
		const day = 86_400_000;
		const play = film(run("completed", [...sold, step("c1:recibo", 2 * day, 50)], 2 * day + 60));
		expect(play.end).toBeLessThan(10);
	});
	it("shows the undo coming back from the step that failed", () => {
		const play = film(run("compensated", [...sold, step("c1:pix", 30, 700, { state: "failed", error: "recusado" }), step("undo:pedido:cancelar", 740, 5, { kind: "undo" })]));
		expect(lookAt(play, named("pix").id, play.end).look).toBe("fail");
		expect(lookAt(play, named("pedido").id, play.end).look).toBe("undone");
		const wire = placed.wires.find((one) => one.to === named("pix").id);
		expect(wire && wireAt(play, wire, play.end)).toEqual({ there: 1, back: 1 });
	});
	it("an undo that failed is a failure", () => {
		const play = film(run("stuck", [...sold, step("undo:pedido:cancelar", 740, 5, { kind: "undo", state: "failed" })], null));
		expect(lookAt(play, named("pedido").id, play.end).look).toBe("fail");
	});
	it("an open run stands at the step it is in, and leaves room", () => {
		const play = film(run("waiting", [...sold, step("c1:pago", 0, 0, { kind: "wait", state: "waiting", startedAtMs: undefined })], null), 5000);
		expect(lookAt(play, named("pago").id, play.end).look).toBe("run");
		expect(play.span).toBeGreaterThan(play.end);
	});
	it("a wait that a person stopped did not fail", () => {
		const play = film(run("cancelled", [...sold, step("c1:pago", 0, 0, { kind: "wait", state: "interrupted", startedAtMs: undefined })]));
		expect(lookAt(play, named("pago").id, play.end).look).toBe("idle");
	});
	it("a wait starts where the step before it ended", () => {
		const records = recordsOf(graph, run("waiting", [...sold, step("c1:pago", 0, 0, { kind: "wait", state: "waiting", startedAtMs: undefined })], null), 5000);
		expect(records.get(named("pago").id)?.startMs).toBe(1025);
	});
});

describe("the silhouette", () => {
	const { workflow, entries } = order;
	const path = (...steps: [string, "succeeded" | "failed" | "waiting"][]) => steps.map(([at, state]) => ({ path: at, state }));
	it("is one letter for each block of the first branch", () => {
		expect(shapeOf(workflow, entries)).toBe("hbdtbwb");
	});
	it("follows the branch the run took", () => {
		expect(drawRun(workflow, entries, "completed", path(["cliente", "succeeded"], ["c1:revisar", "succeeded"]))).toEqual({ shape: "hbdb", fills: ["start", "done", "done", "done"] });
	});
	it("shows the failure in its own block, and what was undone before it", () => {
		const { fills } = drawRun(workflow, entries, "compensated", path(["cliente", "succeeded"], ["c1:t0:pedido", "succeeded"], ["c1:pix", "failed"]));
		expect(fills).toEqual(["start", "done", "done", "undone", "fail", "idle", "idle"]);
	});
	it("a wait with something after it is over", () => {
		const { fills } = drawRun(workflow, entries, "completed", path(["cliente", "succeeded"], ["c1:pix", "succeeded"], ["c1:recibo", "succeeded"]));
		expect(fills.at(-2)).toBe("done");
	});
	it("draws a run whose workflow is gone from its steps", () => {
		expect(drawRun(undefined, undefined, "failed", path(["a", "succeeded"], ["b", "failed"])).shape).toBe("hbb");
	});
});

describe("the preview of a value", () => {
	it.each([
		[{ rows: [{ id: 1, nome: "Ana Lima", email: "ana@exemplo.com" }] }, "person"],
		[{ score: 12 }, "number"],
		[[{ id: 1 }, { id: 2 }], "rows"],
		[{ status: 200, body: "ok" }, "http"],
		["Seu pedido saiu para entrega", "text"],
	])("%j is a %s", (value, kind) => expect(ofValue(value)?.kind).toBe(kind));
	it("takes an image only as data, never from an address", () => {
		expect(ofValue({ qr: "data:image/png;base64,AAAA" })?.kind).toBe("image");
		expect(ofValue({ qr: "https://example.com/a.png" })?.kind).not.toBe("image");
	});
	it("shows nothing for nothing", () => expect(ofValue(null)).toBeNull());
});
