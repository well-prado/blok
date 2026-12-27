import { queryOptions, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { v1 } from "@/api/client";

export type NoticeKind = "run_stuck" | "connection" | "queue_dead" | "stream_failing" | "schedule_late" | "alert" | "certificate" | "release" | "blok" | "not_reloaded" | "client_off";

export interface Notice {
	id: string;
	kind: NoticeKind;
	level: "problem" | "warning" | "news";
	count: number;
	read: boolean;
	title: string;
	atMs?: number;
	to: { run?: string; workflow?: string; connection?: string; queue?: string; stream?: string; group?: string; schedule?: string; alert?: string; edge?: string; release?: number; blok?: string; file?: string; line?: number; message?: string };
}

export interface Notices {
	notices: Notice[];
	unread: number;
	/** What could not be looked at: an empty list then does not say that all is well. */
	failed: { of: string }[];
}

const notices = () => queryOptions({ queryKey: ["notices"], queryFn: () => v1<Notices>("/notices"), refetchInterval: 20_000 });
export const useNotices = () => useQuery(notices());

/** Marks as read the ones named, or all of them. */
export function useRead() {
	const cache = useQueryClient();
	return useMutation({
		mutationFn: (ids?: string[]) => v1("/notices/read", { method: "POST", body: ids ? { ids } : {} }),
		onSettled: () => cache.invalidateQueries({ queryKey: ["notices"] }),
	});
}
