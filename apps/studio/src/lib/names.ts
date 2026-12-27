import type { WorkflowInfo } from "@/api/types";

/** `workflows/pedidos/pagar@1` as its folders and its name. A second version says so. */
export function split(id: string): { folders: string[]; name: string } {
	const [path = "", version = "1"] = id.replace(/^workflows\//, "").split("@");
	const parts = path.split("/");
	const name = parts.pop() ?? path;
	return { folders: parts, name: version === "1" ? name : `${name} v${version}` };
}

export interface Folder {
	/** `pedidos/recebidos`. */
	path: string;
	name: string;
	folders: Folder[];
	workflows: WorkflowInfo[];
	/** How many workflows it holds, with those of its folders. */
	total: number;
}

/** The workflows as the folders they live in, by name. */
export function tree(workflows: WorkflowInfo[], empty: string[] = []): Folder {
	const root: Folder = { path: "", name: "", folders: [], workflows: [], total: 0 };
	const place = (names: string[], holds: number) => {
		let at = root;
		at.total += holds;
		for (const name of names) {
			let next = at.folders.find((folder) => folder.name === name);
			if (!next) {
				next = { path: at.path ? `${at.path}/${name}` : name, name, folders: [], workflows: [], total: 0 };
				at.folders.push(next);
			}
			next.total += holds;
			at = next;
		}
		return at;
	};
	for (const workflow of workflows) place(split(workflow.id).folders, 1).workflows.push(workflow);
	for (const path of empty) place(path.split("/"), 0);
	const sort = (folder: Folder) => {
		folder.folders.sort((a, b) => a.name.localeCompare(b.name));
		folder.workflows.sort((a, b) => a.id.localeCompare(b.id));
		folder.folders.forEach(sort);
	};
	sort(root);
	return root;
}

/** The folder at `path`. With none, the first that holds more than one thing: a single folder around everything says nothing. */
export function folderAt(root: Folder, path?: string): Folder | null {
	let at = root;
	if (path) {
		for (const name of path.split("/")) {
			const next = at.folders.find((folder) => folder.name === name);
			if (!next) return null;
			at = next;
		}
		return at;
	}
	while (at.folders.length === 1 && at.folders[0] && !at.workflows.length) at = at.folders[0];
	return at;
}

/** Every workflow a folder holds, with those of its folders. */
export const allOf = (folder: Folder): WorkflowInfo[] => [...folder.workflows, ...folder.folders.flatMap(allOf)];

/** What a step is called: its own name, without the blocks around it. */
export const stepName = (path: string) => path.split(":").pop() ?? path;

/** `asaas/create-charge@1` is of `asaas`. */
export const family = (node: string) => node.replace(/^workflows\//, "").split(/[/@]/)[0] ?? node;
