import { useCallback, useSyncExternalStore } from "react";

const heard = new Set<() => void>();

function read<T>(key: string, start: T): T {
	try {
		const text = localStorage.getItem(key);
		return text == null ? start : (JSON.parse(text) as T);
	} catch {
		return start;
	}
}

/** A choice this browser remembers: the theme, the open folders, the favourites. */
export function useStored<T extends string | boolean | string[]>(name: string, start: T): [T, (value: T) => void] {
	const key = `blok-studio:${name}`;
	const listen = useCallback((tell: () => void) => {
		heard.add(tell);
		addEventListener("storage", tell);
		return () => {
			heard.delete(tell);
			removeEventListener("storage", tell);
		};
	}, []);
	const text = useSyncExternalStore(listen, () => JSON.stringify(read(key, start)));
	const set = useCallback(
		(value: T) => {
			try {
				localStorage.setItem(key, JSON.stringify(value));
			} catch {
				// A browser that keeps nothing still works, without the memory.
			}
			for (const tell of heard) tell();
		},
		[key],
	);
	return [JSON.parse(text) as T, set];
}

export type Theme = "dark" | "light";

export function applyTheme() {
	document.documentElement.dataset.theme = read<Theme>("blok-studio:theme", "dark");
}
