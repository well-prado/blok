import type { PanelQuery, PanelType } from "@/lib/dashboard/types";
import { t } from "@/lib/lang";

/** What a tile may show, or an alert may watch, without anybody writing a query. */
export type Measure = "runs" | "failed" | "good" | "half" | "p95" | "retries";
export type By = "" | "workflow" | "status" | "step";

export interface Ask {
	measure: Measure;
	/** A workflow's id, a variable of the panel (`$workflow`), or all of them. */
	workflow: string;
	by: By;
}

interface About {
	text: string;
	unit: string;
	decimals?: number;
	by: By[];
}

export const MEASURES: Record<Measure, About> = {
	runs: { text: t("Execuções"), unit: "short", decimals: 0, by: ["", "workflow", "status"] },
	failed: { text: t("Falhas"), unit: "short", decimals: 0, by: ["", "workflow"] },
	good: { text: t("Deram certo"), unit: "percentunit", decimals: 1, by: ["", "workflow"] },
	half: { text: t("Metade em até"), unit: "ms", by: ["", "workflow", "step"] },
	p95: { text: t("95% em até"), unit: "ms", by: ["", "workflow", "step"] },
	retries: { text: t("Tentativas de novo"), unit: "short", decimals: 0, by: ["", "workflow", "step"] },
};

export const BY: Record<By, string> = { "": t("nada"), workflow: "workflow", status: t("resultado"), step: t("bloco") };

/** A run that waits or tries again is counted once it ends. */
export const ENDED = 'code!~"workflow_suspended|run_retrying"';

const from = (workflow: string) => (workflow ? [`workflow${workflow.startsWith("$") ? "=~" : "="}"${workflow}"`] : []);
const where = (...filters: string[]) => `{${filters.join(",")}}`;

/** The query of a measure. A line counts what happened between two points; any other drawing, in the whole range. */
export function query({ measure, workflow, by }: Ask, type: PanelType): PanelQuery {
	const line = type === "timeseries";
	const range = line ? "$__interval" : "$__range";
	const wide = line ? "$__rate_interval" : "$__range";
	const groups = by === "step" ? "workflow, step" : by;
	const sum = groups ? `sum by (${groups}) ` : "sum";
	const runs = (range: string, ...more: string[]) => `${sum}(increase(blok_workflow_runs_total${where(ENDED, ...more, ...from(workflow))}[${range}]))`;
	const time = (part: number) => `histogram_quantile(${part}, sum by (${groups ? `le, ${groups}` : "le"}) (increase(blok_${by === "step" ? "step" : "workflow"}_duration_ms_bucket${where(...from(workflow))}[${wide}])))`;
	const legend = by && { legend: by === "step" ? "{{workflow}} {{step}}" : `{{${by}}}` };
	const expr = {
		runs: () => runs(range),
		failed: () => runs(range, 'status="error"'),
		good: () => `${runs(wide, 'status="ok"')} / ${runs(wide)}`,
		half: () => time(0.5),
		p95: () => time(0.95),
		retries: () => `${sum}(increase(blok_step_retries_total${where(...from(workflow))}[${range}]))`,
	}[measure]();
	return { expr, ...legend };
}

/** The workflow a query reads, when it names only one. */
export const workflowIn = (expr: string) => expr.match(/workflow=~?"([^"]*)"/)?.[1] ?? "";

/** What a query asks, when it is one of ours. A query somebody wrote is left as it is. */
export function readQuery(expr: string, type: PanelType): Ask | undefined {
	const workflow = workflowIn(expr);
	for (const measure of Object.keys(MEASURES) as Measure[]) {
		for (const by of MEASURES[measure].by) {
			const ask = { measure, workflow, by };
			if (query(ask, type).expr === expr) return ask;
		}
	}
	return undefined;
}
