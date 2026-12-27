import type { LinkProps } from "@tanstack/react-router";
import type { RunRow, WorkflowInfo } from "@/api/types";
import { nodeName } from "@/blocks/names";
import { iconOf } from "@/canvas/graph";
import type { IconName } from "@/ds";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { AREAS } from "@/shell/areas";
import type { Found } from "./api";

type To = Pick<LinkProps, "to" | "params" | "search">;

export interface FoundRow {
	key: string;
	group: "found" | "go" | "ask";
	icon: IconName;
	text: string;
	note?: string;
	/** Drawn at the end of the row. */
	workflow?: WorkflowInfo;
	run?: RunRow;
	/** Where it goes. The row that asks in words has none. */
	link?: To;
}

interface Doing {
	/** The id the app knows it by, where it is the app that says who may. */
	id?: string;
	text: string;
	/** Other words a person may type for it. */
	words: string;
	icon: IconName;
	link: To;
}

/** What can be done from anywhere. One shows up here once its screen exists. */
const DOINGS: Doing[] = [
	...AREAS.map((area) => ({ text: area.name, words: "also" in area ? area.also.join(" ") : "", icon: area.icon, link: { to: area.to } })),
	{ text: "Streams", words: t("grupos partição"), icon: "stream", link: { to: "/streams" } },
	{ text: t("Agenda"), words: t("cron horário relógio"), icon: "clock", link: { to: "/schedules" } },
	{ text: "Logs", words: t("linhas registro"), icon: "code", link: { to: "/panels/logs" } },
	{ text: t("Alertas"), words: t("avisos regras"), icon: "bell", link: { to: "/panels/alerts" } },
	{ text: t("Modelos"), words: t("receitas prontos exemplos"), icon: "sheet", link: { to: "/blocks/templates" } },
	{ text: t("Ajustes"), words: t("configurações tema"), icon: "gear", link: { to: "/settings" } },
	{ id: "connection.new", text: t("Conectar um serviço"), words: t("nova conexão chave conta"), icon: "plus", link: { to: "/connections", search: { new: true } } },
	{ id: "node.new", text: t("Escrever um bloco"), words: t("novo node código"), icon: "plus", link: { to: "/blocks/new" } },
	{ id: "runs.failed", text: t("Execuções que falharam"), words: t("erros presas"), icon: "warn", link: { to: "/runs", search: { tab: "failed" } } },
];

/** Without accents or capitals, as people type. */
export const plain = (text: string) => text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();

/** What the box offers for the words typed: what the app found, then where to go and what to do. */
export function rowsOf(typed: string, found: Found | undefined, workflows: WorkflowInfo[], actions: string[], has: (to: string) => boolean = () => true): FoundRow[] {
	const words = plain(typed).split(/\s+/).filter(Boolean);
	const known = new Map(workflows.map((one) => [one.id, one]));
	const rows: FoundRow[] = [];
	if (words.length) {
		for (const { id } of found?.workflows?.hits ?? []) {
			rows.push({ key: `workflow ${id}`, group: "found", icon: "flow", text: split(id).name, note: split(id).folders.join("/"), workflow: known.get(id), link: { to: "/w/$", params: { _splat: id } } });
		}
		for (const run of found?.runs?.hits ?? []) {
			const name = run.number ? t("nº {number}", { number: run.number }) : run.id;
			rows.push({ key: `run ${run.id}`, group: "found", icon: "play", text: t("{name}, {name2}", { name, name2: split(run.workflow).name }), run, link: { to: "/runs/$id", params: { id: run.id } } });
		}
		for (const { workflow, at, name } of found?.blocks?.hits ?? []) {
			rows.push({ key: `block ${workflow} ${at}`, group: "found", icon: "cube", text: name, note: split(workflow).name, link: { to: "/w/$", params: { _splat: workflow }, search: { block: at } } });
		}
		for (const node of found?.nodes?.hits ?? []) {
			rows.push({ key: `node ${node.id}`, group: "found", icon: iconOf(node.id), text: nodeName(node), note: node.id, link: { to: "/blocks/node/$", params: { _splat: node.id } } });
		}
		for (const { name } of found?.connections?.hits ?? []) {
			rows.push({ key: `connection ${name}`, group: "found", icon: "plug", text: name, note: t("conexão"), link: { to: "/connections", search: { open: name } } });
		}
	}
	for (const { id, text, words: also, icon, link } of DOINGS) {
		if ((id && !actions.includes(id)) || !has(String(link.to))) continue;
		const all = plain(`${text} ${also}`);
		if (words.every((word) => all.includes(word))) rows.push({ key: `go ${text}`, group: "go", icon, text, link });
	}
	return rows;
}

/** The last row, for whoever may ask in words: a change of the workflow on the page, or a new one. */
export function askRow(typed: string, workflow: string | undefined): FoundRow {
	const words = typed.trim();
	return { key: "ask", group: "ask", icon: "pen", text: words ? t("Pedir em palavras: “{words}”", { words }) : t("Pedir em palavras"), note: workflow && split(workflow).name };
}
