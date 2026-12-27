import { useQueries, useQuery } from "@tanstack/react-query";
import { useMemo } from "react";
import { queries } from "./hooks";
import type { EntryView, WorkflowInfo } from "./types";

export interface Known {
	info: WorkflowInfo;
	entries?: EntryView[];
}

/** The workflows as the lists draw them. The blocks of the ones on the page are read one by one. */
export function useKnown(ids: string[]): Map<string, Known> {
	const all = useQuery(queries.workflows()).data;
	const wanted = useMemo(() => [...new Set(ids)].filter((id) => all?.some((one) => one.id === id)).sort(), [ids, all]);
	const details = useQueries({
		queries: wanted.map((id) => ({ ...queries.workflow(id), staleTime: 60_000 })),
		combine: (answers) => answers.map((answer) => answer.data),
	});
	return useMemo(() => {
		const known = new Map<string, Known>((all ?? []).map((info) => [info.id, { info }]));
		for (const detail of details) if (detail) known.set(detail.workflow.id, { info: detail.workflow, entries: detail.entries });
		return known;
	}, [all, details]);
}
