import type { Query } from "@/api/client";
import type { RunRow, RunStatus, ScheduleRuns, WorkflowInfo } from "@/api/types";
import { count, duration } from "@/lib/format";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { lookOf } from "@/lib/triggers";

export type Tab = "open" | "failed" | "undone";

/** What the address of the list carries. */
export interface RunsSearch {
	tab?: Tab;
	q?: string;
	workflow?: string;
	/** Minutes back from now. */
	last?: number;
	/** Took at least this long, in ms. */
	min?: number;
	by?: string;
}

const STATES: Record<Tab, RunStatus[]> = {
	open: ["running", "queued", "waiting", "retrying", "unwinding"],
	failed: ["failed", "stuck"],
	undone: ["compensated"],
};

export const PERIODS = [
	{ value: "60", text: t("Última hora") },
	{ value: "1440", text: t("Últimas 24 horas") },
	{ value: "10080", text: t("Últimos 7 dias") },
	{ value: "43200", text: t("Últimos 30 dias") },
];

export const TIMES = [1000, 10_000, 60_000, 600_000, 3_600_000].map((ms) => ({ value: String(ms), text: duration(ms) }));

export const STARTERS = [
	{ value: "http", text: t("Requisição") },
	{ value: "cron", text: t("Agenda") },
	{ value: "queue", text: t("Fila") },
	{ value: "stream", text: "Stream" },
	{ value: "channel", text: t("Canal") },
	{ value: "mcp", text: t("Ferramenta") },
	{ value: "run", text: t("Outra execução") },
	{ value: "runs", text: t("Falha de outra") },
	{ value: "rerun", text: t("Rodada de novo") },
	{ value: "cli", text: "Terminal" },
];

const word = (options: { value: string; text: string }[], value: string | number | undefined) => options.find((one) => one.value === String(value))?.text;

/** A search as the API's filters. The minute is whole, so that the same list keeps its name in the cache. */
export function toQuery(search: RunsSearch, now = Date.now()): Query {
	return {
		status: search.tab && STATES[search.tab].join(","),
		q: search.q,
		workflow: search.workflow,
		sinceMs: search.last && Math.floor(now / 60_000 - search.last) * 60_000,
		minMs: search.min,
		startedBy: search.by,
	};
}

/** The filters in use, each with the words of its chip. */
export function chips(search: RunsSearch): { key: keyof RunsSearch; text: string }[] {
	const all: { key: keyof RunsSearch; text?: string }[] = [
		{ key: "workflow", text: search.workflow && split(search.workflow).name },
		{ key: "last", text: word(PERIODS, search.last) },
		{ key: "min", text: search.min ? t("Mais de {time}", { time: duration(search.min) }) : undefined },
		{ key: "by", text: word(STARTERS, search.by) },
	];
	return all.filter((one): one is { key: keyof RunsSearch; text: string } => !!one.text);
}

const known = <T extends string>(value: unknown, options: readonly T[]) => options.find((one) => one === value);
const number = (value: unknown) => (Number(value) > 0 ? Number(value) : undefined);
const text = (value: unknown) => (typeof value === "string" && value ? value : typeof value === "number" ? String(value) : undefined);

/** Whatever the address says, as a search the page understands. */
export function readSearch(raw: Record<string, unknown>): RunsSearch {
	return {
		tab: known(raw.tab, ["open", "failed", "undone"]),
		q: text(raw.q),
		workflow: text(raw.workflow),
		last: number(raw.last),
		min: number(raw.min),
		by: known(
			raw.by,
			STARTERS.map((one) => one.value),
		),
	};
}

/** Who a person would say started it: somebody, what it is about, or what set it off. */
export function starterOf(run: RunRow, workflow: WorkflowInfo | undefined): string {
	if (run.subject) return run.subject;
	// `@batch` and its kind are BLOK's own marks, not what a run is about.
	const tag = Object.entries(run.tags ?? {}).find(([name]) => !name.startsWith("@"));
	if (tag) return `${tag[0]} ${tag[1]}`;
	const trigger = workflow?.triggers.find((one) => one.kind === run.startedBy);
	if (trigger) {
		const { word: method, sub } = lookOf(trigger);
		return run.startedBy === "http" ? `${method} ${sub}` : sub;
	}
	return word(STARTERS, run.startedBy ?? undefined) ?? run.startedBy ?? "";
}

/** The runs with what each schedule ran put where its newest one goes. A page still to come has the older ones. */
export function together(runs: RunRow[], schedules: ScheduleRuns[], more: boolean): (RunRow | ScheduleRuns)[] {
	const oldest = more ? (runs.at(-1)?.startedAtMs ?? 0) : 0;
	const at = (one: RunRow | ScheduleRuns) => ("run" in one ? one.run : one).startedAtMs;
	// One that ran once is a run like the others.
	const joined = schedules.filter((one) => one.run.startedAtMs >= oldest).map((one) => (one.times > 1 ? one : one.run));
	return [...runs, ...joined].sort((a, b) => at(b) - at(a));
}

/** `3.600 vezes na última hora, 2 falharam`. */
export function timesOf({ times, window, failed }: ScheduleRuns): string {
	const wrong = failed ? `, ${count(failed)} ${failed === 1 ? t("falhou") : t("falharam")}` : "";
	return (window === "hour" ? t("{count} vezes na última hora", { count: count(times) }) : t("{count} vezes hoje", { count: count(times) })) + wrong;
}

/** A cell of a sheet. One that a spreadsheet would run as a formula stays text. */
const cell = (value: unknown) => {
	const plain = value == null ? "" : String(value);
	const safe = /^[=+\-@\t\r]/.test(plain) ? `'${plain}` : plain;
	return /[",\n\r]/.test(safe) ? `"${safe.replaceAll('"', '""')}"` : safe;
};

export function toCsv(runs: RunRow[]): string {
	const head = ["number", "id", "workflow", "status", "startedAt", "durationMs", "startedBy", "subject", "tags", "errorCode"];
	const rows = runs.map((run) => [
		run.number,
		run.id,
		run.workflow,
		run.status,
		new Date(run.startedAtMs).toISOString(),
		run.durationMs,
		run.startedBy,
		run.subject,
		Object.entries(run.tags ?? {})
			.map(([name, value]) => `${name}:${value}`)
			.join(" "),
		run.errorCode,
	]);
	return [head, ...rows].map((row) => row.map(cell).join(",")).join("\r\n");
}
