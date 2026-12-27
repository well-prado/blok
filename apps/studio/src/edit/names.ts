import type { Definition, WorkflowInfo } from "@/api/types";
import { split } from "@/lib/names";
import { type DraftInfo, idOf } from "./api";

/** What somebody typed as a name a file may have: "Pagar com Pix" is `pagar-com-pix`. */
export const slug = (text: string) =>
	text
		.normalize("NFD")
		.replace(/[̀-ͯ]/g, "")
		.toLowerCase()
		.replace(/[^a-z0-9/]+/g, "-")
		.replace(/-*\/+-*/g, "/")
		.replace(/^[-/]+|[-/]+$/g, "");

export const idFor = (folder: string, name: string, version = "1") => `workflows/${folder ? `${folder}/` : ""}${slug(name)}@${version}`;

export const folderOf = (id: string) => split(id).folders.join("/");

/** The first name nobody has: `criar-copia`, then `criar-copia-2`. */
export function freeId(id: string, taken: Set<string>): string {
	const [path = "", version = "1"] = id.split("@");
	for (let turn = 1; ; turn++) {
		const next = `${path}${turn === 1 ? "" : `-${turn}`}@${version}`;
		if (!taken.has(next)) return next;
	}
}

const up = (id: string) => "../".repeat(split(id).folders.length + 3);

export const blank = (id: string): Definition => ({ $schema: `${up(id)}.blok/project-workflow.schema.json`, name: nameOf(id), trigger: {}, steps: [] });

export const nameOf = (id: string) => id.replace(/^workflows\//, "").split("@")[0] ?? id;

/** A workflow nobody saved yet, as the list shows it. */
export function drafted(drafts: DraftInfo[], known: WorkflowInfo[]): WorkflowInfo[] {
	const ids = new Set(known.map((one) => one.id));
	return drafts
		.filter((draft) => draft.new && /^workflows\/v\d+\/.+\.json$/.test(draft.file) && !draft.file.endsWith(".test.json"))
		.map((draft) => idOf(draft.file))
		.filter((id) => !ids.has(id))
		.map((id) => ({ id, name: nameOf(id), description: null, version: null, triggers: [], language: "json", draft: true }));
}
