import type { LinkProps } from "@tanstack/react-router";
import type { RunRow, WorkflowInfo } from "@/api/types";
import { nodeName } from "@/blocks/names";
import { iconOf } from "@/canvas/graph";
import type { IconName } from "@/ds";
import { split } from "@/lib/names";
import { AREAS } from "@/shell/areas";
import type { Found } from "./api";

type To = Pick<LinkProps, "to" | "params" | "search">;

export interface FoundRow {
	key: string;
	group: "found" | "go";
	icon: IconName;
	text: string;
	note?: string;
	/** Drawn at the end of the row. */
	workflow?: WorkflowInfo;
	run?: RunRow;
	link: To;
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
	{ text: "Streams", words: "grupos partição", icon: "stream", link: { to: "/streams" } },
	{ text: "Agenda", words: "cron horário relógio", icon: "clock", link: { to: "/schedules" } },
	{ text: "Logs", words: "linhas registro", icon: "code", link: { to: "/panels/logs" } },
	{ text: "Alertas", words: "avisos regras", icon: "bell", link: { to: "/panels/alerts" } },
	{ text: "Modelos", words: "receitas prontos exemplos", icon: "sheet", link: { to: "/blocks/templates" } },
	{ text: "Ajustes", words: "configurações tema", icon: "gear", link: { to: "/settings" } },
	{ id: "connection.new", text: "Conectar um serviço", words: "nova conexão chave conta", icon: "plus", link: { to: "/connections", search: { new: true } } },
	{ id: "node.new", text: "Escrever um bloco", words: "novo node código", icon: "plus", link: { to: "/blocks/new" } },
	{ id: "runs.failed", text: "Execuções que falharam", words: "erros presas", icon: "warn", link: { to: "/runs", search: { tab: "failed" } } },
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
			const name = run.number ? `nº ${run.number}` : run.id;
			rows.push({ key: `run ${run.id}`, group: "found", icon: "play", text: `${name}, ${split(run.workflow).name}`, run, link: { to: "/runs/$id", params: { id: run.id } } });
		}
		for (const { workflow, at, name } of found?.blocks?.hits ?? []) {
			rows.push({ key: `block ${workflow} ${at}`, group: "found", icon: "cube", text: name, note: split(workflow).name, link: { to: "/w/$", params: { _splat: workflow }, search: { block: at } } });
		}
		for (const node of found?.nodes?.hits ?? []) {
			rows.push({ key: `node ${node.id}`, group: "found", icon: iconOf(node.id), text: nodeName(node), note: node.id, link: { to: "/blocks/node/$", params: { _splat: node.id } } });
		}
		for (const { name } of found?.connections?.hits ?? []) {
			rows.push({ key: `connection ${name}`, group: "found", icon: "plug", text: name, note: "conexão", link: { to: "/connections", search: { open: name } } });
		}
	}
	for (const { id, text, words: also, icon, link } of DOINGS) {
		if ((id && !actions.includes(id)) || !has(String(link.to))) continue;
		const all = plain(`${text} ${also}`);
		if (words.every((word) => all.includes(word))) rows.push({ key: `go ${text}`, group: "go", icon, text, link });
	}
	return rows;
}
