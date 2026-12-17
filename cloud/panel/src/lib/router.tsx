// A tiny history router: four screens do not need a routing library.
import { type AnchorHTMLAttributes, type MouseEvent, useSyncExternalStore } from "react";

const listeners = new Set<() => void>();
const emit = () => {
	for (const fn of listeners) fn();
};
if (typeof window !== "undefined") window.addEventListener("popstate", emit);

export function navigate(to: string, opts: { replace?: boolean } = {}) {
	history[opts.replace ? "replaceState" : "pushState"](null, "", to);
	window.scrollTo?.(0, 0);
	emit();
}

export function usePath() {
	return useSyncExternalStore(
		(fn) => {
			listeners.add(fn);
			return () => listeners.delete(fn);
		},
		() => window.location.pathname,
	);
}

/** Matches "/projects/:id/:tab?" style patterns; returns the params or null. */
export function match(pattern: string, path: string): Record<string, string> | null {
	const p = pattern.split("/").filter(Boolean);
	const s = path.split("/").filter(Boolean);
	const out: Record<string, string> = {};
	if (s.length > p.length) return null;
	for (const [i, part] of p.entries()) {
		const seg = s[i];
		const optional = part.endsWith("?");
		if (seg === undefined) {
			if (!optional) return null;
			continue;
		}
		if (part.startsWith(":")) out[part.slice(1).replace("?", "")] = decodeURIComponent(seg);
		else if (part !== seg) return null;
	}
	return out;
}

export function Link({ to, onClick, ...rest }: AnchorHTMLAttributes<HTMLAnchorElement> & { to: string }) {
	const go = (e: MouseEvent<HTMLAnchorElement>) => {
		onClick?.(e);
		if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
		e.preventDefault();
		navigate(to);
	};
	return <a href={to} onClick={go} {...rest} />;
}
