import { Search } from "lucide-react";
import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { LEVEL_COLOR, LogPanel } from "@/components/LogPanel";
import type { Project } from "@/lib/api";
import { clock } from "@/lib/format";
import { useApi, useDebounced, useLogStream } from "@/lib/hooks";
import { cn } from "@/lib/utils";

export function LogsTab({ p }: { p: Project }) {
	const api = useApi();
	const [q, setQ] = useState("");
	const [level, setLevel] = useState<"all" | "warn">("all");
	const query = useDebounced(q.trim(), 300);
	const stream = useLogStream(`${p.id}:${query}:${level}`, "", (after) => api.runtimeLogs(p.id, { q: query, level, after }));
	const deploys = useQuery({ queryKey: ["deploys", p.id], queryFn: () => api.deploys(p.id) });
	const current = deploys.data?.find((d) => d.id === p.current_deploy_id);
	const asleep = p.status === "asleep" && stream.loaded && !stream.lines.length;

	return (
		<>
			<div className="flex flex-wrap items-center gap-2.5">
				<div className="relative flex-[1_1_280px]">
					<label htmlFor="lq" className="sr-only">
						Filter logs
					</label>
					<Search aria-hidden="true" className="absolute left-3 top-3.5 size-4 text-muted-foreground" />
					<input
						id="lq"
						type="search"
						placeholder="Filter: a path, a node, a run id"
						value={q}
						onChange={(e) => setQ(e.target.value)}
						className="h-11 w-full rounded-[10px] border border-[#e5e5e5] bg-white pl-9 pr-3 text-base"
					/>
				</div>
				<div role="group" aria-label="Level" className="flex rounded-[10px] bg-[#f0f0f0] p-[3px]">
					{(
						[
							["all", "All"],
							["warn", "Warnings and errors"],
						] as const
					).map(([k, label]) => (
						<button
							key={k}
							type="button"
							aria-pressed={level === k}
							onClick={() => setLevel(k)}
							className={cn(
								"h-[38px] cursor-pointer rounded-lg px-3 font-medium",
								level === k && "bg-white shadow-[0_1px_2px_rgba(0,0,0,.08)]",
							)}
						>
							{label}
						</button>
					))}
				</div>
			</div>
			<LogPanel
				label="Runtime log"
				className="rounded-[14px]"
				bar={
					<span className="flex w-full items-center gap-2 px-2">
						<span aria-hidden="true" className={cn("size-[7px] rounded-full", asleep ? "bg-[#737373]" : "bg-[#22c55e]")} />
						{asleep ? "Asleep" : "Following production"}
						{current ? ` · deploy #${current.n}` : ""}
						<span className="ml-auto">Today</span>
					</span>
				}
				empty={
					stream.error
						? `Could not read the log: ${stream.error.message}. Retrying.`
						: !stream.loaded
							? "Loading…"
							: query || level === "warn"
								? `No line matches${query ? ` “${query}”` : ""}.`
								: p.status === "asleep"
								? "Asleep: no replica is running. Lines appear when a request or a cron wakes the app."
								: "No logs yet."
				}
				rows={stream.lines.map((l, i) => ({
					key: String(i),
					time: clock(l.t, true),
					level: { label: l.level.toUpperCase(), color: LEVEL_COLOR[l.level] ?? "#a3a3a3" },
					source: l.source,
					text: l.text,
					color: l.source === "host" ? "#a3a3a3" : "#e5e5e5",
					highlight: l.level === "error",
				}))}
			/>
		</>
	);
}
