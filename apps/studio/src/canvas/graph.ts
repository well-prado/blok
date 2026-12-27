import type { EntryView, WorkflowDetail } from "@/api/types";
import type { IconName } from "@/ds";
import { ICONS as ICON_PATHS } from "@/ds/icons";
import { duration } from "@/lib/format";
import { t } from "@/lib/lang";
import { family, stepName } from "@/lib/names";
import { type StartLook, lookOf } from "@/lib/triggers";

/** A block of the canvas. */
export interface Block {
	/** Its JSON pointer in the definition, or `start:0` for what starts the workflow. */
	id: string;
	/** `new` is the empty place where a person is choosing a block. */
	kind: "start" | "step" | "wait" | "fail" | "decision" | "transaction" | "new";
	name: string;
	/** Under the name: its node's family, or a wait's time. */
	ref: string;
	icon: IconName;
	/** The path of its step in a run. */
	path?: string;
	node?: string;
	/** The workflow it calls. */
	calls?: string;
	start?: StartLook;
	/** Runs once for each item. */
	each?: boolean;
	/** Its own condition: without it the step is skipped. */
	when?: string;
	off?: boolean;
	lines?: { first: number; last: number };
	/** The steps inside a transaction. */
	steps?: Block[];
	/** Its fields as written: `[name, value]`. */
	fields: [name: string, value: string][];
	undo?: string;
	/** The steps whose data it reads, by block id. */
	reads: string[];
	/** Of a decision: what each way out is for, and the block it goes to. */
	exits?: { on: string; to: string }[];
}

/** Blocks one after the other. */
export type Sequence = Item[];

export interface Lane {
	label?: string;
	items: Sequence;
	/** The JSON pointer of its list, where a block may go in. */
	list?: string;
}

export type Item =
	| { type: "block"; block: Block }
	/** A decision's branches, or steps at the same time (no `block`). */
	| { type: "fork"; block?: Block; lanes: Lane[] };

export interface Graph {
	starts: Block[];
	items: Sequence;
	/** Every block, those inside a transaction too. */
	blocks: Map<string, Block>;
}

type Written = Record<string, unknown>;

function at(root: unknown, pointer: string): Written {
	let value = root;
	for (const key of pointer.split("/").slice(1)) value = (value as Written | undefined)?.[key.replaceAll("~1", "/").replaceAll("~0", "~")];
	return (typeof value === "object" && value !== null ? value : {}) as Written;
}

const TEMPLATE = /\$\{([^}]*)\}/g;

/** `${cliente.rows.0.id}` as `cliente.rows.0.id`; text around it stays. */
export function plain(value: unknown): string {
	const text = typeof value === "string" ? value : JSON.stringify(value) ?? "";
	const only = /^\$\{([^}]*)\}$/.exec(text);
	return only?.[1] ?? text.replace(TEMPLATE, "$1");
}

/** The names a value reads: `cliente` of `${cliente.rows}`. */
function namesIn(value: unknown): string[] {
	const text = typeof value === "string" ? value : (JSON.stringify(value) ?? "");
	return [...text.matchAll(TEMPLATE)].map((match) => /^[\w-]+/.exec(match[1]?.trim() ?? "")?.[0] ?? "");
}

const ICONS: [RegExp, IconName][] = [
	[/^db\/|sql|postgres|mysql|mongo|redis|kv\//, "db"],
	[/mail|resend|sendgrid|smtp/, "mail"],
	[/slack|discord|telegram|chat|avisos|notif/, "chat"],
	[/whatsapp|twilio|sms|phone/, "phone"],
	[/pix|qr/, "qr"],
	[/stripe|asaas|money|billing|ledger|pay|saldo/, "coin"],
	[/sheet|csv|xlsx/, "sheet"],
	[/anthropic|openai|ai\/|text\/|markdown|render/, "pen"],
	[/^(queue|run|stream)\//, "stream"],
	[/http|url|webhook/, "globe"],
	[/auth|password|jwt|otp|crypto|captcha|fraud|valid/, "shield"],
	[/user|people|contact|hubspot/, "user"],
	[/time|cron/, "clock"],
	[/file|storage|zip|html/, "file"],
];

/** The icon a contract names, when the Studio has it. */
export const iconFor = (node: { id: string; icon: string | null }): IconName => (node.icon && node.icon in ICON_PATHS ? (node.icon as IconName) : iconOf(node.id));

export function iconOf(node: string): IconName {
	if (node.startsWith("workflows/")) return "flow";
	return ICONS.find(([words]) => words.test(node.toLowerCase()))?.[1] ?? "code";
}

function fieldsOf(inputs: unknown): [string, string][] {
	const all: [string, string][] = [];
	for (const [name, value] of Object.entries((inputs ?? {}) as Written)) {
		// The parameters of a query say more than their list.
		if (name === "params" && value && typeof value === "object" && !Array.isArray(value)) all.push(...fieldsOf(value));
		else all.push([name, plain(value)]);
	}
	return all;
}

export function buildGraph(detail: Pick<WorkflowDetail, "definition" | "entries" | "workflow">): Graph {
	const { definition, workflow } = detail;
	const blocks = new Map<string, Block>();
	/** The last block of each name, for the lines that say where data comes from. */
	const named = new Map<string, string>();

	const reads = (value: unknown) => [...new Set(namesIn(value))].map((name) => named.get(name)).filter((id): id is string => !!id);
	const keep = (block: Block) => {
		blocks.set(block.id, block);
		if (block.path) named.set(stepName(block.path), block.id);
		return block;
	};

	const step = (entry: EntryView): Block => {
		const written = at(definition, entry.at);
		const node = entry.node ?? "";
		const undo = entry.undo?.map((one) => one.node ?? one.kind).join(", ");
		return keep({
			id: entry.at,
			kind: "step",
			name: stepName(entry.path ?? String(written.name ?? "")),
			ref: node,
			icon: iconOf(node),
			path: entry.path,
			node,
			calls: entry.calls,
			each: written.each != null,
			when: typeof written.if === "string" ? plain(written.if) : undefined,
			off: entry.off,
			lines: entry.lines,
			fields: [...(written.each == null ? [] : [[t("para cada"), plain(written.each)] as [string, string]]), ...fieldsOf(written.inputs)],
			undo,
			reads: reads([written.inputs, written.if, written.each]),
		});
	};

	const wait = (entry: EntryView): Block => {
		const written = at(definition, entry.at);
		const how = written.wait as Written | string | number | undefined;
		const event = typeof how === "object" ? how?.event : undefined;
		const time = typeof how === "object" ? (how?.timeout ?? how?.for ?? how?.until) : how;
		const fields: [string, string][] = [];
		if (event != null) fields.push([t("evento"), plain(event)]);
		if (time != null) fields.push([t("prazo"), span(time)]);
		return keep({
			id: entry.at,
			kind: "wait",
			name: typeof written.name === "string" ? written.name : t("espera"),
			ref: time == null ? t("sem prazo") : span(time),
			icon: "clock",
			path: entry.path,
			lines: entry.lines,
			fields,
			reads: reads(how),
		});
	};

	const decision = (entry: EntryView, id: string, rule: unknown): Block =>
		keep({ id, kind: "decision", name: plain(rule), ref: "", icon: "branch", lines: entry.lines, fields: [[t("regra"), plain(rule)]], reads: reads(rule) });

	const item = (entry: EntryView): Item => {
		switch (entry.kind) {
			case "wait":
				return { type: "block", block: wait(entry) };
			case "transaction": {
				const written = at(definition, entry.at);
				const id = entry.at;
				const steps = flatten(entry.entries ?? []).map((one) => (one.kind === "wait" ? wait(one) : step(one)));
				const name = typeof written.transaction === "string" ? written.transaction : t("transação");
				return { type: "block", block: keep({ id, kind: "transaction", name, ref: "", icon: "db", steps, fields: [], reads: [], lines: entry.lines }) };
			}
			case "conditions": {
				const branches = entry.branches ?? [];
				const block = decision(entry, entry.at, branches[0]?.if ?? "");
				const lanes: Lane[] = branches.map((branch, index) => ({
					list: `${branch.at}/${branch.if ? "steps" : "else"}`,
					label: index === 0 ? undefined : branch.if ? plain(branch.if) : t("senão"),
					items: (branch.entries ?? []).map(item),
				}));
				// Without an else the run goes on past the branches.
				if (branches.every((branch) => branch.if)) lanes.push({ label: t("senão"), items: [], list: `${entry.at}/conditions/+else` });
				block.exits = lanes.map((lane) => ({ on: lane.label ?? t("sim"), to: firstName(lane.items) }));
				return { type: "fork", block, lanes };
			}
			case "parallel":
				return { type: "fork", lanes: (entry.entries ?? []).map((one) => ({ items: [item(one)] })) };
			case "fail": {
				const written = at(definition, entry.at);
				const block = keep({
					id: entry.at,
					kind: "fail",
					name: plain(written.fail ?? t("erro")),
					ref: t("erro"),
					icon: "x",
					lines: entry.lines,
					fields: written.message == null ? [] : [[t("mensagem"), plain(written.message)]],
					reads: [],
				});
				if (written.if == null) return { type: "block", block };
				const rule = decision(entry, `${entry.at}/if`, written.if);
				return { type: "fork", block: rule, lanes: [{ items: [] }, { label: t("sim"), items: [{ type: "block", block }] }] };
			}
			default:
				if ("+new" in at(definition, entry.at)) return { type: "block", block: keep({ id: entry.at, kind: "new", name: t("Novo bloco"), ref: "", icon: "plus", fields: [], reads: [] }) };
				return { type: "block", block: step(entry) };
		}
	};

	const triggers = workflow.triggers.length ? workflow.triggers : [undefined];
	const starts = triggers.map((trigger, index): Block => {
		const start = lookOf(trigger);
		return keep({ id: `start:${index}`, kind: "start", name: start.short, ref: "", icon: "bolt", start, fields: [], reads: [] });
	});
	named.set("request", "start:0");
	named.set("auth", "start:0");
	return { starts, items: detail.entries.map(item), blocks };
}

/** Where a way out goes. */
function firstName(items: Sequence): string {
	const [first] = items;
	return !first ? t("segue") : first.type === "block" ? first.block.name : (first.block?.name ?? t("juntos"));
}

/** The steps of blocks inside a transaction, which draws them one under the other. */
function flatten(entries: EntryView[]): EntryView[] {
	return entries.flatMap((entry) => {
		if (entry.kind === "step" || entry.kind === "wait") return [entry];
		return flatten([...(entry.entries ?? []), ...(entry.branches ?? []).flatMap((branch) => branch.entries)]);
	});
}

const UNIT: Record<string, number> = { ms: 1, s: 1000, m: 60_000, h: 3_600_000, d: 86_400_000 };

/** `30m` as `30 min`; a template stays as it is. */
export function span(time: unknown): string {
	if (typeof time === "number") return duration(time);
	const parts = /^(\d+)(ms|s|m|h|d)$/.exec(String(time));
	return parts ? duration(Number(parts[1]) * (UNIT[parts[2] ?? "s"] ?? 1)) : plain(time);
}

/** Whether the run goes on after these blocks: a `fail` with no condition ends it. */
export function goesOn(items: Sequence): boolean {
	const last = items.at(-1);
	if (!last) return true;
	if (last.type === "block") return last.block.kind !== "fail";
	return last.lanes.some((lane) => goesOn(lane.items));
}

/** A block's short name of its node: `antifraude` of `antifraude/pontuar@1`. */
export const refOf = (block: Block) => (block.kind === "step" ? family(block.ref) : block.ref);
