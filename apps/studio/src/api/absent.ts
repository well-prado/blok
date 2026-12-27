import { useSyncExternalStore } from "react";
import { ApiError } from "./client";

/** A process of the app whose numbers and lines the last answer lacks. */
export interface Absent {
	replica: string;
	why: string;
}

let absent: Absent[] = [];
const heard = new Set<() => void>();

/** Keeps who is missing from an answer, and gives the answer back. */
export function noted<T extends { missing?: Absent[] }>(answer: T): T {
	const names = (list: Absent[]) => list.map((one) => one.replica).join();
	const now = answer.missing ?? [];
	if (names(now) !== names(absent)) {
		absent = now;
		for (const tell of heard) tell();
	}
	return answer;
}

export const useAbsent = () =>
	useSyncExternalStore(
		(tell) => {
			heard.add(tell);
			return () => heard.delete(tell);
		},
		() => absent,
	);

/** Nobody is there to say what it keeps: another thing than keeping nothing. */
export const isAway = (error: unknown) => error instanceof ApiError && ["app_away", "app_did_not_answer"].includes(String(error.body.errorType));
