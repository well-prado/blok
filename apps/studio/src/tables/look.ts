import { useLocation, useNavigate } from "@tanstack/react-router";
import type { Look } from "./api";

declare module "@tanstack/react-router" {
	interface HistoryState {
		look?: Look;
	}
}

const EVERYTHING: Look = {};

/** What is asked of the table on the page, kept with the page in the browser's history. */
export function useLook(name: string): [Look, (next: Look) => void] {
	const look = useLocation({ select: (location) => location.state.look }) ?? EVERYTHING;
	const go = useNavigate();
	return [look, (next) => go({ to: "/tables/$name", params: { name }, state: { look: next } })];
}
