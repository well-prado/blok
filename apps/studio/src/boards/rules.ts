import type { AlertView } from "@/api/observe";
import { flat } from "@/blocks/words";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { workflowIn } from "./measures";
import { unitText } from "./series";

export interface Target {
	via: "mail" | "notifications" | "webhooks";
	to?: string;
	url?: string;
	channels?: string[];
	sendResolved?: boolean;
	workflow?: string;
}

export interface Rule {
	alert: string;
	expr: string;
	for?: string;
	severity?: "critical" | "warning" | "info";
	annotations?: Record<string, string>;
	notify?: Target[];
	[more: string]: unknown;
}

export interface RuleFile {
	defaults?: { notify?: Target[]; [more: string]: unknown };
	groups: { name: string; notify?: Target[]; rules: Rule[]; [more: string]: unknown }[];
	[more: string]: unknown;
}

/** What the rules `blokctl obs add alerting` writes are about, for a person, and the unit of what they compare. */
const KNOWN: Record<string, [title: string, unit?: string]> = {
	BlokWorkflowErrorRate: [t("Muitas falhas"), "percentunit"],
	BlokWorkflowP99Latency: [t("Workflow lento"), "ms"],
	BlokStepP99Latency: [t("Bloco lento"), "ms"],
	BlokStepRetries: [t("Muitas tentativas"), "ops"],
	BlokJournalDown: [t("Banco fora do ar")],
	BlokJournalLag: [t("Execuções atrasadas"), "s"],
	BlokOrphanedRuns: [t("Execuções abandonadas")],
	BlokStuckRunningRun: [t("Execução presa"), "s"],
	BlokDurableRunsRetrying: [t("Muitas execuções tentando")],
	BlokTargetDown: [t("App fora do ar")],
	BlokDbPoolSaturated: [t("Banco sem conexão livre"), "percentunit"],
	BlokSqlP99Latency: [t("Banco lento"), "ms"],
	BlokRunHistoryLost: [t("Histórico perdido")],
	BlokTraceWriterBacklog: [t("Histórico atrasado")],
	BlokOtlpSpansLost: [t("Rastros perdidos")],
};

export type Watch = "part" | "failed" | "time" | "stuck" | "late";

/** What an alert may watch without a query, and what the person compares it with. */
export const WATCHES: Record<Watch, { text: string; title: string; unit: string; sign: string; limit: string; severity: Rule["severity"]; expr: (filter: string) => string }> = {
	part: {
		text: t("Falhas, em %"),
		title: t("Muitas falhas"),
		unit: "percent",
		sign: "%",
		limit: "2",
		severity: "critical",
		expr: (filter) => `100 * sum by (workflow) (rate(blok_workflow_runs_total{status="error"${filter}}[5m])) / sum by (workflow) (rate(blok_workflow_runs_total{status=~"ok|error"${filter}}[5m]))`,
	},
	failed: { text: t("Falhas em 5 min"), title: t("Muitas falhas"), unit: "short", sign: t("falhas"), limit: "3", severity: "critical", expr: (filter) => `sum by (workflow) (increase(blok_workflow_runs_total{status="error"${filter}}[5m]))` },
	time: { text: t("Quanto demora"), title: t("Workflow lento"), unit: "s", sign: t("segundos"), limit: "2", severity: "warning", expr: (filter) => `histogram_quantile(0.95, sum by (le, workflow) (rate(blok_workflow_duration_ms_bucket{${filter.slice(1)}}[5m]))) / 1000` },
	stuck: { text: t("Execuções presas"), title: t("Execuções presas"), unit: "short", sign: t("execuções"), limit: "0", severity: "critical", expr: (filter) => `sum by (workflow) (blok_durable_runs{status="stuck"${filter}})` },
	late: { text: t("Execuções atrasadas"), title: t("Execuções atrasadas"), unit: "s", sign: t("segundos"), limit: "60", severity: "critical", expr: (filter) => `max by (workflow) (blok_durable_run_due_lag_seconds{${filter.slice(1)}})` },
};

export interface Asked {
	watch: Watch;
	workflow: string;
	limit: number;
}

export const watched = ({ watch, workflow }: Pick<Asked, "watch" | "workflow">) => WATCHES[watch].expr(workflow && `,workflow="${workflow}"`);

/** What a rule watches, when it is one of ours: a rule somebody wrote is left as it is. */
export function readRule(expr: string): Asked | undefined {
	const [, base, limit] = expr.match(/^(.*) > (\d+(?:\.\d+)?)$/s) ?? [];
	if (!base) return undefined;
	const workflow = workflowIn(base);
	const watch = (Object.keys(WATCHES) as Watch[]).find((one) => watched({ watch: one, workflow }) === base);
	return watch && { watch, workflow, limit: Number(limit) };
}

export const titleOf = (name: string, annotations: Record<string, string> = {}) => annotations.title ?? KNOWN[name]?.[0] ?? name.replace(/^Blok/, "").replace(/([a-z])([A-Z])/g, "$1 $2");

const SPAN: Record<string, string> = { s: "s", m: " min", h: " h", d: t(" dias") };
export const spanText = (span: string) => span.replace(/^(\d+)([smhd])$/, (_, many: string, unit: string) => `${many}${SPAN[unit]}`);

const unitOf = (name: string, expr: string) => {
	const asked = readRule(expr);
	return asked ? WATCHES[asked.watch].unit : KNOWN[name]?.[1];
};

/** `mais de 2%, por 5 min`. */
export function whenOf({ alert, expr, for: span }: Rule): string {
	const [, sign = "", number] = expr.match(/\s(>=|<=|==|>|<)\s*(\d+(?:\.\d+)?)/) ?? [];
	const word = { ">": t("mais de"), ">=": t("de|at least"), "<": t("menos de"), "<=": t("até") }[sign];
	const what = sign === "==" && number === "0" ? t("não responde") : word && number ? `${word} ${unitText(Number(number), unitOf(alert, expr))}` : t("sua conta");
	return span && !/^0/.test(span) ? t("{what}, por {time}", { what, time: spanText(span) }) : what;
}

export const targetText = ({ via, to, url }: Target) => {
	if (via !== "webhooks") return to ?? t("todos");
	try {
		return new URL(url ?? "").host;
	} catch {
		return url ?? t("endereço");
	}
};

/** The group of the alerts made here. */
export const GROUP = "studio";

export interface Line {
	key: string;
	rule?: Rule;
	/** Where the rule is in the file. */
	at?: [group: number, rule: number];
	alert?: AlertView;
	notify: Target[];
}

/** The rules of the file, each with what it says now, one line for each thing that is wrong; the wrong first. */
export function linesOf(file: RuleFile | undefined, alerts: AlertView[]): Line[] {
	const live: Line[] = alerts.map((alert) => ({ key: `${alert.rule}:${alert.status === "silenced" ? alert.silencedBy : ""}:${JSON.stringify(alert.labels)}`, alert, notify: [] }));
	const rest: Line[] = [];
	file?.groups.forEach((group, g) =>
		group.rules.forEach((rule, r) => {
			const known: Partial<Line> = { rule, at: [g, r], notify: rule.notify ?? group.notify ?? file.defaults?.notify ?? [] };
			const mine = live.filter(({ alert }) => alert?.labels.alertname === rule.alert || alert?.rule === `${group.name}/${rule.alert}`);
			for (const line of mine) Object.assign(line, known);
			if (!mine.length) rest.push({ key: `${group.name}/${rule.alert}`, notify: [], ...known });
		}),
	);
	// What a person made here comes before what came with the app.
	const own = (line: Line) => Number(file?.groups[line.at?.[0] ?? -1]?.name === GROUP);
	return [...live, ...rest.sort((a, b) => own(b) - own(a))];
}

/** Every place the file already tells, once. */
export const targetsOf = (file: RuleFile): Target[] => {
	const all = [...(file.defaults?.notify ?? []), ...file.groups.flatMap((group) => [...(group.notify ?? []), ...group.rules.flatMap((rule) => rule.notify ?? [])])];
	return [...new Map(all.map((one) => [JSON.stringify(one), one])).values()];
};

/** The name of an alert is an identifier: `Muitas falhas` of `pedidos/criar` is `MuitasFalhasPedidosCriar`. */
export function alertName(title: string, workflow: string, taken: string[]): string {
	const words = flat(`${title} ${workflow && [...split(workflow).folders, split(workflow).name].join(" ")}`).match(/[a-z0-9]+/g) ?? [t("alerta")];
	const name = words.map((word) => word.charAt(0).toUpperCase() + word.slice(1)).join("").replace(/^(\d)/, "_$1");
	let free = name;
	for (let more = 2; taken.includes(free); more += 1) free = `${name}${more}`;
	return free;
}

/** The file with a rule put in the place it had, or added, or taken out. */
export function withRule(file: RuleFile, at: Line["at"], rule: Rule | undefined): RuleFile {
	if (at) {
		const groups = file.groups.map((group, g) => (g === at[0] ? { ...group, rules: group.rules.flatMap((one, r) => (r === at[1] ? (rule ? [rule] : []) : [one])) } : group));
		return { ...file, groups: groups.filter((group) => group.rules.length) };
	}
	if (!rule) return file;
	const has = file.groups.some(({ name }) => name === GROUP);
	return { ...file, groups: has ? file.groups.map((group) => (group.name === GROUP ? { ...group, rules: [...group.rules, rule] } : group)) : [...file.groups, { name: GROUP, rules: [rule] }] };
}

/** The rule a person asked for. What an old one had besides is kept. */
export function makeRule({ watch, workflow, limit }: Asked, span: string, notify: Target[] | undefined, name: string, old?: Rule): Rule {
	const about = WATCHES[watch];
	const value = about.unit === "s" ? "{{ $value | humanizeDuration }}" : `{{ $value | humanize }}${about.unit === "percent" ? "%" : ""}`;
	return {
		...old,
		alert: name,
		expr: `${watched({ watch, workflow })} > ${limit}`,
		for: span,
		severity: old?.severity ?? about.severity,
		annotations: { ...old?.annotations, title: about.title, summary: t("{{ $labels.workflow }}: {value}, passou de {limit}{what}", { value, limit, what: about.unit === "percent" ? "%" : ` ${about.sign}` }) },
		notify,
	};
}
