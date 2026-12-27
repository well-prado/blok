import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiError } from "@/api/client";
import type { Definition } from "@/api/types";
import { type OpenFile, type Problem, checkDraft, dropDraft, edits, keepDraft, saveFile } from "./api";

/** Typing in one field is one step back, not one for each letter. */
const JOINED = 1500;
const MOST_BACK = 200;
const NONE: Problem[] = [];

export const textOf = (definition: Definition) => `${JSON.stringify(definition, null, 2)}\n`;

export function readText(text: string | null | undefined): Definition | null {
	if (!text) return null;
	try {
		const value = JSON.parse(text) as Definition;
		if (typeof value !== "object" || value === null) return null;
		return { ...value, steps: Array.isArray(value.steps) ? value.steps : [], trigger: value.trigger ?? {} };
	} catch {
		return null;
	}
}

interface History {
	past: Definition[];
	now: Definition;
	future: Definition[];
	joined?: { name: string; at: number };
}

export interface Conflict {
	theirs: OpenFile;
	/** Somebody saved the file, or another window has a newer draft. */
	why: "file" | "draft";
}

export interface DraftWork {
	/** What the person is writing. Null while it loads, or when the file is not JSON. */
	definition: Definition | null;
	/** What the file says. */
	saved: Definition | null;
	dirty: boolean;
	isNew: boolean;
	error: unknown;
	broken: boolean;
	problems: Problem[];
	/** Whether the problems are of what is on the page now. */
	checked: boolean;
	conflict: Conflict | null;
	canUndo: boolean;
	canRedo: boolean;
	change: (next: Definition, joined?: string) => void;
	undo: () => void;
	redo: () => void;
	save: () => Promise<boolean>;
	/** Throws away what was not saved. */
	drop: () => Promise<void>;
	/** After a conflict: go on with one of the two. */
	take: (whose: "mine" | "theirs") => void;
	text: () => string;
}

/** A workflow under change: every step can go back, and nothing is lost when the page closes. */
export function useDraft(file: string | undefined, on: boolean): DraftWork {
	const cache = useQueryClient();
	const open = useQuery({ ...edits.file(file ?? ""), enabled: !!file && on });
	const [base, setBase] = useState<OpenFile | null>(null);
	const [history, setHistory] = useState<History | null>(null);
	const [problems, setProblems] = useState<{ of: Definition | null; list: Problem[] }>({ of: null, list: NONE });
	const [conflict, setConflict] = useState<Conflict | null>(null);
	/** The hash of the draft the app holds of this page. */
	const draft = useRef<string | null>(null);
	const queue = useRef<Promise<unknown>>(Promise.resolve());
	const now = history?.now ?? null;
	const saved = useMemo(() => readText(base?.text), [base]);
	const text = now && textOf(now);
	const dirty = !!now && (!base?.text || !saved || text !== textOf(saved));

	const start = useCallback((read: OpenFile, mine?: Definition) => {
		const first = mine ?? readText(read.draft?.text ?? read.text);
		draft.current = read.draft?.hash ?? null;
		setBase(read);
		setConflict(null);
		setHistory(first && { past: [], now: first, future: [] });
	}, []);

	// The file as the app reads it, every few seconds: somebody may save it in an editor.
	const read = open.data;
	useEffect(() => {
		if (!read) return;
		if (!base) {
			start(read);
			if (read.draft?.fileChanged) setConflict({ theirs: read, why: "file" });
			return;
		}
		if (read.hash === base.hash) return;
		if (dirty) setConflict({ theirs: read, why: "file" });
		else start(read);
	}, [read, base, dirty, start]);

	const inOrder = useCallback(<T,>(work: () => Promise<T>): Promise<T> => {
		const next = queue.current.then(work, work);
		queue.current = next.catch(() => {});
		return next;
	}, []);

	// The draft is kept a moment after the last change.
	const hash = base?.hash ?? null;
	const started = !!base;
	useEffect(() => {
		if (!file || !started || !text || conflict) return;
		if (!dirty && !draft.current) return;
		const due = setTimeout(() => {
			inOrder(async () => {
				if (!dirty && draft.current) {
					await dropDraft(file, draft.current);
					draft.current = null;
				} else if (dirty) {
					const kept = await keepDraft(file, text, hash, draft.current);
					draft.current = kept.draft.hash;
				}
			}).catch(async (error) => {
				if (!(error instanceof ApiError) || error.code !== "draft_changed") return;
				setConflict({ theirs: await cache.fetchQuery({ ...edits.file(file), staleTime: 0 }), why: "draft" });
			});
		}, 700);
		return () => clearTimeout(due);
	}, [file, started, text, dirty, hash, conflict, inOrder, cache]);

	// What is wrong with it, as it is written.
	useEffect(() => {
		if (!file || !now || !text) return;
		const stop = new AbortController();
		const due = setTimeout(() => {
			checkDraft(file, text, stop.signal)
				.then((answer) => setProblems({ of: now, list: answer.problems }))
				.catch(() => {});
		}, 350);
		return () => {
			clearTimeout(due);
			stop.abort();
		};
	}, [file, now, text]);

	const change = useCallback((next: Definition, joined?: string) => {
		setHistory((old) => {
			if (!old || JSON.stringify(old.now) === JSON.stringify(next)) return old;
			const at = Date.now();
			const same = !!joined && old.joined?.name === joined && at - old.joined.at < JOINED;
			return { past: same ? old.past : [...old.past, old.now].slice(-MOST_BACK), now: next, future: [], joined: joined ? { name: joined, at } : undefined };
		});
	}, []);
	const undo = useCallback(() => {
		setHistory((old) => {
			const last = old?.past.at(-1);
			return old && last ? { past: old.past.slice(0, -1), now: last, future: [old.now, ...old.future] } : old;
		});
	}, []);
	const redo = useCallback(() => {
		setHistory((old) => {
			const [next, ...future] = old?.future ?? [];
			return old && next ? { past: [...old.past, old.now], now: next, future } : old;
		});
	}, []);

	const save = async () => {
		if (!file || !text) return false;
		try {
			await inOrder(async () => {
				await saveFile(file, text, hash, draft.current);
				draft.current = null;
			});
		} catch (error) {
			if (!(error instanceof ApiError) || (error.code !== "file_changed" && error.code !== "draft_changed")) throw error;
			setConflict({ theirs: await cache.fetchQuery({ ...edits.file(file), staleTime: 0 }), why: error.code === "file_changed" ? "file" : "draft" });
			return false;
		}
		const after = await cache.fetchQuery({ ...edits.file(file), staleTime: 0 });
		setBase(after);
		cache.invalidateQueries({ queryKey: ["edit", "drafts"] });
		cache.invalidateQueries({ queryKey: ["publish"] });
		// `blokctl dev` loads the new version a moment after the file changed.
		for (const wait of [0, 700, 2000]) setTimeout(() => ["workflows", "workflow", "map"].forEach((key) => cache.invalidateQueries({ queryKey: [key] })), wait);
		return true;
	};

	const drop = async () => {
		if (!file) return;
		await inOrder(async () => {
			if (draft.current) await dropDraft(file, draft.current);
			draft.current = null;
		});
		cache.invalidateQueries({ queryKey: ["edit", "drafts"] });
		if (base) start({ ...base, draft: null });
	};

	const take = (whose: "mine" | "theirs") => {
		if (!conflict) return;
		const { theirs, why } = conflict;
		if (whose === "mine" && now) {
			draft.current = theirs.draft?.hash ?? null;
			setBase(theirs);
			setConflict(null);
			return;
		}
		if (why === "draft") return start(theirs);
		const old = theirs.draft?.hash ?? draft.current;
		if (file && old) inOrder(() => dropDraft(file, old)).catch(() => {});
		start({ ...theirs, draft: null });
	};

	return {
		definition: now,
		saved,
		dirty,
		isNew: !!base && base.text === null,
		error: open.error,
		broken: !!base && !history,
		problems: problems.list,
		checked: problems.of === now,
		conflict,
		canUndo: !!history?.past.length,
		canRedo: !!history?.future.length,
		change,
		undo,
		redo,
		save,
		drop,
		take,
		text: () => text ?? "",
	};
}
