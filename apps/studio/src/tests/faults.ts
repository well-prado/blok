import { t } from "@/lib/lang";
import { stepName } from "@/lib/names";
import type { FaultResult } from "./api";

/** The columns of the grid: what may go wrong at a step, in few words. */
export const FAULTS = [
	{ fault: "crashBefore", name: t("cai antes") },
	{ fault: "crashAfter", name: t("cai depois") },
	{ fault: "stepTwice", name: t("chega 2 vezes") },
	{ fault: "loseLease", name: t("perde a vez") },
	{ fault: "cancel", name: t("é parado") },
	{ fault: "fail", name: t("falha") },
] as const;

const PLANS: [RegExp, string][] = [
	[/^crash before/, "crashBefore"],
	[/^crash after/, "crashAfter"],
	[/^step delivered twice/, "stepTwice"],
	[/^undo delivered twice/, "undoTwice"],
	[/^lease lost/, "loseLease"],
	[/^step fails/, "fail"],
	[/^run stopped/, "cancel"],
];

export interface FaultLine {
	key: string;
	name: string;
	/** What each fault did, by its name. */
	cells: Map<string, FaultResult>;
}

/** A line for each block that changes something, then one for each undo. */
export function faultLines(results: FaultResult[]): FaultLine[] {
	const lines = new Map<string, FaultLine>();
	for (const result of results) {
		const fault = result.fault ?? PLANS.find(([plan]) => plan.test(result.plan))?.[1] ?? result.plan;
		const undo = fault === "undoTwice";
		const number = /#(\d+)$/.exec(result.plan)?.[1] ?? "?";
		const step = result.step?.replace(/\[\d+\]$/, "");
		// `undo:pix:devolver` undoes `pix`.
		const undone = /(?:^|:)undo:([^:]+)/.exec(step ?? "")?.[1];
		const name = undone ?? (step ? stepName(step) : t("passo {number}", { number }));
		const key = `${undo ? "undo" : "step"} ${undone ?? step ?? number}`;
		const line = lines.get(key) ?? { key, name: undo ? t("desfazer {name}", { name }) : name, cells: new Map() };
		// The same block for many items: one that broke says it for all.
		const cell = undo ? "stepTwice" : fault;
		if (!line.cells.get(cell)?.problems.length) line.cells.set(cell, result);
		lines.set(key, line);
	}
	return [...lines.values()].sort((a, b) => Number(a.key.startsWith("undo")) - Number(b.key.startsWith("undo")));
}

/** `expected status 409 / got 200: {..}` as what was wanted and what came. */
export function saidOf(message: string): { text: string; change?: "+" | "-" }[] {
	return message.split("\n").map((line) => {
		const [, wanted] = /^\s*expected:? (.*)$/.exec(line) ?? [];
		const [, came] = /^\s*(?:but )?got:? (.*)$/.exec(line) ?? [];
		if (wanted !== undefined) return { text: wanted, change: "-" };
		return came !== undefined ? { text: came, change: "+" } : { text: line };
	});
}

/** `[wait_timeout] (workflows/x@1): No signal came` without the parts the screen already says. */
export const plainError = (text: string) => text.replace(/^\[[\w.]+\]\s*(\([^)]*\):?\s*)?/, "");
