import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { GitBranch, Loader2 } from "lucide-react";
import { ErrorState, Soon } from "@/components/bits";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import type { DeploySummary, Project } from "@/lib/api";
import { ago, STEP_NAME, took } from "@/lib/format";
import { POLL_STATUS_MS, useApi } from "@/lib/hooks";
import { Link } from "@/lib/router";
import { cn } from "@/lib/utils";

export const KIND: Record<DeploySummary["kind"], (d: DeploySummary) => string> = {
	push: () => "Push",
	manual: () => "Manual",
	cli: () => "CLI",
	rollback: (d) => (d.rollback_of ? `Rollback to #${d.rollback_of}` : "Rollback"),
};

const OPEN = new Set(["queued", "building", "starting"]);

export const deployDot = (d: DeploySummary) =>
	d.status === "failed" ? "bg-[#ef4444]" : OPEN.has(d.status) ? "bg-[#3b82f6] animate-pulse" : "bg-[#22c55e]";

function statusText(d: DeploySummary) {
	if (d.status === "failed") return d.failed_step ? `Failed at ${STEP_NAME[d.failed_step]}` : "Failed";
	if (d.status === "queued") return "Queued";
	if (d.status === "building") return "Building…";
	if (d.status === "starting") return d.kind === "rollback" ? "Rolling back…" : "Starting…";
	const secs = d.finished_at ? (Date.parse(d.finished_at) - Date.parse(d.created_at)) / 1000 : null;
	if (secs == null) return "Ready";
	return d.kind === "rollback" ? `Rolled back in ${took(secs)}` : `Ready in ${took(secs)}`;
}

export function DeploymentsTab({ p, toast }: { p: Project; toast: (text: string, undo?: () => void) => void }) {
	const api = useApi();
	const qc = useQueryClient();
	const q = useQuery({ queryKey: ["deploys", p.id], queryFn: () => api.deploys(p.id), refetchInterval: POLL_STATUS_MS });

	const refresh = () => {
		qc.invalidateQueries({ queryKey: ["deploys", p.id] });
		qc.invalidateQueries({ queryKey: ["project", p.id] });
	};
	const rollback = useMutation({
		mutationFn: ({ to }: { to: number; from: number; undo?: boolean }) => api.rollback(p.id, to),
		onSuccess: (_, { to, from, undo }) => {
			refresh();
			if (undo) toast(`Production is back on #${to}.`);
			// Undo is a rollback to the deploy you left.
			else toast(`Production is now #${to}. Same image, nothing rebuilt.`, () => rollback.mutate({ to: from, from: to, undo: true }));
		},
	});

	if (q.isPending)
		return (
			<div aria-busy="true" aria-label="Loading deployments" className="overflow-hidden rounded-[14px] bg-white card-ring">
				{[0, 1, 2, 3].map((i) => (
					<div key={i} className="flex items-center gap-3.5 border-t border-[#f0f0f0] px-[18px] py-3.5 first:border-0">
						<Skeleton className="size-2 rounded-full" />
						<div className="flex flex-1 flex-col gap-1.5">
							<Skeleton className="h-4 w-1/2" />
							<Skeleton className="h-3 w-1/3" />
						</div>
						<Skeleton className="h-9 w-28" />
					</div>
				))}
			</div>
		);
	if (q.isError) return <ErrorState error={q.error} retry={() => q.refetch()} />;

	const deploys = q.data;
	// The list has no current id: the project names it.
	const current_deploy_id = p.current_deploy_id;
	const current = deploys.find((d) => d.id === current_deploy_id);
	const busy = rollback.isPending || deploys.some((d) => OPEN.has(d.status));

	return (
		<>
			<section className="overflow-hidden rounded-[14px] bg-white card-ring">
				<div className="flex flex-wrap items-center gap-2.5 border-b border-[#f0f0f0] px-[18px] py-3.5 text-[13px] text-[#525252]">
					<GitBranch aria-hidden="true" className="size-[15px]" />
					<span>
						Every push to <b className="font-semibold text-foreground">{p.branch}</b> deploys to production.
					</span>
					<span className="ml-auto inline-flex items-center gap-2 text-muted-foreground">
						Previews per pull request <Soon />
					</span>
				</div>
				{rollback.isError && <ErrorState className="m-3" error={rollback.error} />}
				{deploys.length === 0 ? (
					<p className="px-[18px] py-6 text-center text-muted-foreground">No deploys yet. Push to {p.branch} or press Redeploy.</p>
				) : (
					<ul>
						{deploys.map((d) => {
							const isCur = d.id === current_deploy_id;
							const target = d.rollback_of ?? d.n;
							const canRoll =
								!isCur &&
								(d.status === "live" || d.status === "superseded") &&
								d.kind !== "rollback" &&
								target !== (current?.rollback_of ?? current?.n);
							return (
								<li
									key={d.id}
									className="flex flex-wrap items-center gap-3.5 border-t border-[#f0f0f0] px-[18px] py-3.5 first:border-0 hover:bg-[#fafafa]"
								>
									<span aria-hidden="true" className={cn("size-2 flex-none rounded-full", deployDot(d))} />
									<Link to={`/deploys/${d.id}`} className="min-w-0 flex-[1_1_280px]">
										<span className="block truncate font-medium">{d.message}</span>
										<span className="block text-[13px] text-muted-foreground">
											#{d.n} · <span className="font-mono">{d.sha}</span>
											{d.branch && ` on ${d.branch}`} · {ago(d.created_at)}
										</span>
									</Link>
									<span className="flex-none rounded-md bg-[#f5f5f5] px-2 py-0.5 text-[13px] font-medium text-[#525252]">
										{KIND[d.kind](d)}
									</span>
									<span
										className={cn(
											"w-[150px] flex-none text-[13px]",
											d.status === "failed" ? "text-[#b91c1c]" : OPEN.has(d.status) ? "text-[#1d4ed8]" : "text-[#525252]",
										)}
									>
										{statusText(d)}
									</span>
									<span className="flex w-[124px] flex-none justify-end">
										{isCur ? (
											<span className="text-[13px] font-medium text-[#15803d]">Current</span>
										) : canRoll ? (
											<Button
												variant="outline"
												size="sm"
												disabled={busy}
												aria-label={`Roll back to deploy #${d.n}`}
												onClick={() => rollback.mutate({ to: d.n, from: current?.rollback_of ?? current?.n ?? d.n })}
											>
												{rollback.isPending && rollback.variables?.to === d.n && (
													<Loader2 aria-hidden="true" className="animate-spin" />
												)}
												Roll back here
											</Button>
										) : d.status === "failed" ? (
											<Button asChild variant="outline" size="sm" className="border-[#fecaca] text-[#b91c1c]">
												<Link to={`/deploys/${d.id}`} aria-label={`See why deploy #${d.n} failed`}>
													See why
												</Link>
											</Button>
										) : null}
									</span>
								</li>
							);
						})}
					</ul>
				)}
			</section>
			<p className="text-[13px] text-muted-foreground">
				Roll back reuses the image and variables of that deploy, so nothing is rebuilt. Migrations are not reversed.
			</p>
		</>
	);
}
