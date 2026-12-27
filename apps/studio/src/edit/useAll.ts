import { useQuery } from "@tanstack/react-query";
import { useMemo } from "react";
import { queries, useCan } from "@/api/hooks";
import type { WorkflowInfo } from "@/api/types";
import { useWaiting, withWaiting } from "@/publish/api";
import { edits } from "./api";
import { drafted } from "./names";

/** Every workflow of the project: the ones that run, the ones waiting to be published and the drafts nobody saved. */
export function useAll(): WorkflowInfo[] {
	const { data } = useQuery(queries.workflows());
	const drafts = useQuery({ ...edits.drafts(), enabled: useCan().edit }).data;
	const waiting = useWaiting();
	return useMemo(() => {
		const known = withWaiting(data ?? [], waiting);
		return [...known, ...drafted(drafts ?? [], known)];
	}, [data, drafts, waiting]);
}
