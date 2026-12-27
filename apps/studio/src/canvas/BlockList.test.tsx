import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { order, run, step } from "@/test/order";
import { BlockList } from "./BlockList";
import { buildGraph } from "./graph";
import { layout } from "./layout";
import { playOf } from "./play";

const graph = buildGraph(order);
const { wires } = layout(graph, () => ({ w: 1, h: 1 }));
const drawn = (detail?: ReturnType<typeof run>, openId: string | null = null) =>
	renderToStaticMarkup(<BlockList graph={graph} play={detail ? playOf(graph, wires, detail) : null} openId={openId} opened={() => ({ facts: [] })} onOpen={() => {}} />);

it("has every way of a workflow", () => {
	const text = drawn();
	for (const name of ["cliente", "venda", "pix", "revisar"]) expect(text).toContain(`>${name}<`);
	expect(text).toContain("POST /pedidos");
});

it("has only the way a run went", () => {
	const sold = drawn(run("completed", [step("cliente", 0, 5), step("c1:t0:pedido", 10, 5), step("c1:t0:saldo", 20, 5)]));
	expect(sold).not.toContain(">revisar<");
	expect(sold).toContain(">venda<");
});

it("opens a transaction on the step that is open inside it", () => {
	const inside = [...graph.blocks.values()].find((block) => block.name === "pedido");
	expect(drawn()).not.toContain(">pedido<");
	expect(drawn(undefined, inside?.id)).toContain(">pedido<");
});
