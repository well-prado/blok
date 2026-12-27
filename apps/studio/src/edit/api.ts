import { keepPreviousData, queryOptions } from "@tanstack/react-query";
import { type Ask, idPath, v1 } from "@/api/client";
import type { RunDetail } from "@/api/types";

export interface Draft {
	text: string;
	hash: string;
	base: string | null;
	fileChanged: boolean;
	savedAtMs: number;
}

export interface OpenFile {
	file: string;
	/** Null when nobody saved it yet. */
	text: string | null;
	hash: string | null;
	draft: Draft | null;
	editable: boolean;
}

export interface Problem {
	code: string;
	severity: "error" | "warning";
	workflow: string;
	at: string | null;
	step: string | null;
	field: string | null;
	message: string;
	suggestion: string | null;
}

export interface NodeInfo {
	id: string;
	title: string;
	family: string;
	icon: string | null;
	description: string;
	source: { kind: "project" | "builtin" | "block" | "catalog"; name?: string; version?: string };
	connections: { handle: string; provider: string; connected: boolean }[];
	effects: string[];
	uses: number;
	/** The command that adds one the project does not have. */
	add?: string;
}

export interface NodeDetail extends NodeInfo {
	contract: { input?: Schema; output?: Schema; [field: string]: unknown };
	leavesAChange: boolean;
}

export interface Schema {
	type?: unknown;
	title?: string;
	description?: string;
	enum?: unknown[];
	properties?: Record<string, Schema>;
	required?: string[];
	items?: Schema;
	default?: unknown;
	[word: string]: unknown;
}

export interface DraftInfo {
	file: string;
	hash: string;
	fileChanged: boolean;
	new?: boolean;
	savedAtMs: number;
}

export interface Rule {
	name: string;
	/** An open rule checks nobody, and says why. */
	open?: string;
}

export function rulesOf(text: string): Rule[] {
	const { access } = JSON.parse(text) as { access?: Record<string, { open?: string }> };
	return Object.entries(access ?? {}).map(([name, rule]) => ({ name, open: rule.open }));
}

export const edits = {
	file: (file: string) => queryOptions({ queryKey: ["edit", "file", file], queryFn: () => v1<OpenFile>(`/files/${idPath(file)}`), refetchInterval: 5_000, staleTime: 0 }),
	drafts: () => queryOptions({ queryKey: ["edit", "drafts"], queryFn: async () => (await v1<{ drafts: DraftInfo[] }>("/drafts")).drafts, refetchInterval: 15_000 }),
	nodes: (words: string) =>
		queryOptions({
			queryKey: ["nodes", words],
			queryFn: () => v1<{ nodes: NodeInfo[]; total: number; catalog: string }>("/nodes", { query: { q: words, limit: 40 } }),
			staleTime: 30_000,
			placeholderData: keepPreviousData,
		}),
	/** The app's access rules (blok.json), which each of its routes has to name one of. */
	rules: () =>
		queryOptions({
			queryKey: ["edit", "rules"],
			queryFn: async () => rulesOf((await v1<{ text: string }>("/source/blok.json")).text),
			staleTime: 30_000,
			retry: false,
		}),
	node: (id: string) => queryOptions({ queryKey: ["node", id], queryFn: () => v1<NodeDetail>(`/nodes/${idPath(id)}`), staleTime: 30_000 }),
};

const put = (path: string, body: unknown): Ask & { path: string } => ({ path, method: "PUT", body });
const send = <T>({ path, ...ask }: Ask & { path: string }) => v1<T>(path, ask);

export const keepDraft = (file: string, text: string, base: string | null, draft: string | null) => send<{ draft: Draft }>(put(`/drafts/${idPath(file)}`, { text, base: base ?? undefined, draft: draft ?? undefined }));
export const dropDraft = (file: string, draft: string) => v1<unknown>(`/drafts/${idPath(file)}`, { method: "DELETE", query: { draft } });
export const saveFile = (file: string, text: string, base: string | null, draft: string | null) => send<OpenFile>(put(`/files/${idPath(file)}`, { text, base: base ?? undefined, draft: draft ?? undefined }));
export const checkDraft = (file: string, text: string, signal?: AbortSignal) => v1<{ ok: boolean; problems: Problem[] }>("/check", { method: "POST", body: { file, text }, signal });

export interface Try {
	file: string;
	text: string;
	until?: string;
	request?: { body?: unknown; query?: unknown; params?: unknown; headers?: unknown };
	case?: string;
	run?: string;
	auth?: { subject: string };
	confirm?: string[];
	pins?: Record<string, unknown>;
}

export interface Tried extends RunDetail {
	stopped?: { at: string; why: "until" | "event" | "secret" | "effect" };
}

export const tryDraft = (body: Try, signal?: AbortSignal) => v1<Tried>("/try", { method: "POST", body, signal });

export interface FileChange {
	action: "move" | "copy" | "delete";
	file: string;
	to?: string;
	force?: boolean;
	dryRun?: boolean;
}

export const changeFiles = (change: FileChange) => v1<{ changes: { action: string; file: string; to?: string }[]; byHand: string[]; done: boolean }>("/changes", { method: "POST", body: change });

/** `workflows/pedidos/criar@1` lives in `workflows/v1/pedidos/criar/criar.json`. */
export function fileOf(id: string): string {
	const [path = "", version = "1"] = id.replace(/^workflows\//, "").split("@");
	return `workflows/v${version}/${path}/${path.split("/").pop()}.json`;
}

export function idOf(file: string): string {
	const [, version = "1", path = ""] = /^workflows\/v(\d+)\/(.+)\/[^/]+$/.exec(file) ?? [];
	return `workflows/${path}@${version}`;
}
