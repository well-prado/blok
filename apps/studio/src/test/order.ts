import type { RunDetail, RunStep, WorkflowDetail } from "@/api/types";
import { entriesOf } from "@/canvas/entries";

const definition: WorkflowDetail["definition"] = {
	name: "pedidos/pagar",
	trigger: { http: { method: "POST", path: "/pedidos" } },
	steps: [
		{ name: "cliente", node: "db/query@1", inputs: { params: { id: "${request.body.cliente}" } } },
		{
			conditions: [
				{
					if: "${cliente.score} < 70",
					steps: [
						{
							transaction: "venda",
							steps: [
								{ name: "pedido", node: "db/write@1", inputs: { total: "${cliente.id}" }, undo: [{ name: "cancelar", node: "db/write@1" }] },
								{ name: "saldo", node: "db/write@1", inputs: {} },
							],
						},
						{ name: "pix", node: "pix/cobrar@1", inputs: {} },
						{ name: "pago", wait: { event: "pix.recebido", timeout: "30m" } },
						{ name: "recibo", node: "mail/send@1", inputs: { nome: "${cliente.nome}" } },
					],
				},
				{ else: [{ name: "revisar", node: "avisos/enviar@1", inputs: {} }] },
			],
		},
	],
};

/** An order: a decision, a transaction, a payment, a wait and a message. */
export const order: WorkflowDetail = {
	workflow: { id: "workflows/pedidos/pagar@1", name: "pedidos/pagar", description: null, version: null, triggers: [{ kind: "http", of: "POST /pedidos" }] },
	definition,
	entries: entriesOf(definition),
	links: [],
};

export const step = (path: string, from: number, ms: number, more: Partial<RunStep> = {}): RunStep => ({
	path,
	kind: "step",
	state: "succeeded",
	startedAtMs: 1000 + from,
	durationMs: ms,
	attempts: 1,
	input: { kept: false },
	output: { kept: false },
	...more,
});

export const run = (status: RunDetail["run"]["status"], steps: RunStep[], ended: number | null = 900): RunDetail => ({
	run: {
		id: "run_1",
		workflow: order.workflow.id,
		status,
		durable: true,
		startedAtMs: 1000,
		endedAtMs: ended && 1000 + ended,
		durationMs: ended,
		error: null,
		input: { kept: false },
		output: { kept: false },
	},
	workflow: definition,
	workflowFrom: "run",
	workflowIsCurrent: true,
	steps,
	moreSteps: false,
});
