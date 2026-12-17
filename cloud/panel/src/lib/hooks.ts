import { createContext, useContext, useEffect, useRef, useState } from "react";
import type { Api, BuildChunk } from "./api";

export const ApiContext = createContext<Api | null>(null);

export function useApi(): Api {
	const api = useContext(ApiContext);
	if (!api) throw new Error("ApiContext missing");
	return api;
}

export const POLL_LOGS_MS = 2000;
export const POLL_STATUS_MS = 5000;

export interface LogPage<T, C> {
	lines: T[];
	next: C;
	done?: boolean;
}

/**
 * A build log chunk as whole lines. `next` stops after the last newline, so a
 * line cut mid-way is fetched again whole on the next poll (offsets are bytes).
 */
export function chunkLines(chunk: BuildChunk, after: number): LogPage<string, number> {
	const cut = chunk.done ? chunk.text.length : chunk.text.lastIndexOf("\n") + 1;
	const whole = chunk.text.slice(0, cut);
	const lines = whole ? whole.split("\n") : [];
	if (lines.at(-1) === "") lines.pop();
	const next = chunk.done ? chunk.next : after + new TextEncoder().encode(whole).length;
	return { lines, next, done: chunk.done };
}

/**
 * Polls a log with `?after=<cursor>` every 2 s while mounted (panel-v1 uses
 * polling, not SSE). `key` restarts from `start`; `done` stops it.
 */
export function useLogStream<T, C>(key: string, start: C, fetchPage: ((after: C) => Promise<LogPage<T, C>>) | null) {
	const [lines, setLines] = useState<T[]>([]);
	const [done, setDone] = useState(false);
	const [error, setError] = useState<Error | null>(null);
	const [loaded, setLoaded] = useState(false);
	const fetchRef = useRef(fetchPage);
	fetchRef.current = fetchPage;
	const enabled = fetchPage !== null;

	useEffect(() => {
		if (!enabled) return;
		let cursor = start;
		let stop = false;
		let timer: ReturnType<typeof setTimeout> | undefined;
		setLines([]);
		setDone(false);
		setError(null);
		setLoaded(false);
		const tick = async () => {
			const fetchNow = fetchRef.current;
			if (!fetchNow) return;
			try {
				if (!document.hidden) {
					const page = await fetchNow(cursor);
					if (stop) return;
					cursor = page.next;
					if (page.lines.length) setLines((l) => l.concat(page.lines));
					setLoaded(true);
					setError(null);
					if (page.done) {
						setDone(true);
						return;
					}
				}
			} catch (e) {
				if (stop) return;
				setError(e as Error);
			}
			timer = setTimeout(tick, POLL_LOGS_MS);
		};
		tick();
		return () => {
			stop = true;
			clearTimeout(timer);
		};
	}, [key, enabled]);

	return { lines, done, error, loaded };
}

/** Re-renders every second while `on`, for elapsed timers. */
export function useNow(on: boolean) {
	const [now, setNow] = useState(Date.now());
	useEffect(() => {
		if (!on) return;
		const t = setInterval(() => setNow(Date.now()), 1000);
		return () => clearInterval(t);
	}, [on]);
	return now;
}

export function useDebounced<T>(value: T, ms: number) {
	const [v, setV] = useState(value);
	useEffect(() => {
		const t = setTimeout(() => setV(value), ms);
		return () => clearTimeout(t);
	}, [value, ms]);
	return v;
}

export async function copy(text: string) {
	try {
		await navigator.clipboard.writeText(text);
		return true;
	} catch {
		return false;
	}
}
