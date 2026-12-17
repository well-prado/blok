import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowUpRight, Loader2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { ErrorState, StatusLabel } from "@/components/bits";
import { Shell } from "@/components/Shell";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import type { Pending, Project } from "@/lib/api";
import { host, PLAN_NAME, STEP_NAME } from "@/lib/format";
import { POLL_STATUS_MS, useApi } from "@/lib/hooks";
import { navigate } from "@/lib/router";
import { DeploymentsTab } from "./project/Deployments";
import { LogsTab } from "./project/Logs";
import { OverviewTab } from "./project/Overview";
import { SettingsTab } from "./project/Settings";

const TABS = [
	["overview", "Overview"],
	["deployments", "Deployments"],
	["logs", "Logs"],
	["settings", "Settings"],
] as const;

export function ProjectPage({ id, tab }: { id: string; tab: string }) {
	const api = useApi();
	const qc = useQueryClient();
	const pq = useQuery({ queryKey: ["project", id], queryFn: () => api.project(id), refetchInterval: POLL_STATUS_MS });
	const settings = useQuery({
		queryKey: ["settings", id],
		queryFn: () => api.settings(id),
		// A domain being verified or issued moves on by itself: follow it.
		refetchInterval: (q) =>
			q.state.data?.domains.some((d) => d.status === "verifying" || d.status === "issuing") ? POLL_STATUS_MS : false,
	});
	const p = pq.data;
	const [toast, setToast] = useState<{ text: string; undo?: () => void } | null>(null);
	const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
	useEffect(() => () => clearTimeout(timer.current), []);
	const show = (text: string, undo?: () => void) => {
		clearTimeout(timer.current);
		setToast({ text, undo });
		timer.current = setTimeout(() => setToast(null), 6000);
	};

	const redeploy = useMutation({
		mutationFn: (applyPending: boolean) => api.redeploy(id, applyPending),
		onSuccess: ({ deploy_id }) => {
			qc.invalidateQueries({ queryKey: ["settings", id] });
			navigate(`/deploys/${deploy_id}`);
		},
	});

	return (
		<Shell project={p ? { id, name: p.name } : undefined}>
			<Tabs value={tab} onValueChange={(t) => navigate(t === "overview" ? `/projects/${id}` : `/projects/${id}/${t}`)}>
				<div className="border-b border-[#ebebeb] bg-white">
					<div className="mx-auto flex max-w-[1120px] flex-col gap-[18px] px-[max(16px,3vw)] pt-7">
						{pq.isPending ? (
							<div aria-busy="true" aria-label="Loading the project" className="flex flex-col gap-2 pb-4">
								<Skeleton className="h-8 w-56" />
								<Skeleton className="h-4 w-96 max-w-full" />
							</div>
						) : pq.isError ? (
							<ErrorState className="mb-4" error={pq.error} retry={() => pq.refetch()} />
						) : (
							p && <Header p={p} onRedeploy={() => redeploy.mutate(false)} busy={redeploy.isPending} />
						)}
						<TabsList variant="line" aria-label="Project" className="-mb-px h-auto gap-1 overflow-x-auto p-0">
							{TABS.map(([k, l]) => (
								<TabsTrigger
									key={k}
									value={k}
									className="h-11 flex-none rounded-none border-0 border-b-2 border-transparent px-3 text-[#737373] after:hidden data-[state=active]:border-foreground data-[state=active]:text-foreground"
								>
									{l}
								</TabsTrigger>
							))}
						</TabsList>
					</div>
				</div>
				<div className="mx-auto flex w-full max-w-[1120px] flex-col gap-5 px-[max(16px,3vw)] pb-[120px] pt-7">
					{redeploy.isError && <ErrorState error={redeploy.error} />}
					<TabsContent value="overview" className="flex flex-col gap-5">
						{p && <OverviewTab p={p} />}
					</TabsContent>
					<TabsContent value="deployments" className="flex flex-col gap-5">
						{p && <DeploymentsTab p={p} toast={show} />}
					</TabsContent>
					<TabsContent value="logs" className="flex flex-col gap-2.5">
						{p && <LogsTab p={p} />}
					</TabsContent>
					<TabsContent value="settings" className="flex flex-col gap-5">
						{p && <SettingsTab p={p} settings={settings} />}
					</TabsContent>
				</div>
			</Tabs>

			{toast ? (
				<div
					role="status"
					className="fixed bottom-6 left-1/2 z-40 flex -translate-x-1/2 items-center gap-3.5 rounded-xl bg-[#0a0a0a] py-2.5 pl-[18px] pr-2.5 text-white shadow-[0_16px_40px_rgba(0,0,0,.25)]"
				>
					<span>{toast.text}</span>
					{toast.undo && (
						<Button
							size="sm"
							className="bg-[#262626] hover:bg-[#333]"
							onClick={() => {
								clearTimeout(timer.current);
								setToast(null);
								toast.undo?.();
							}}
						>
							Undo
						</Button>
					)}
				</div>
			) : (
				settings.data?.pending && (
					<StagedBar
						pending={settings.data.pending}
						busy={redeploy.isPending}
						onDiscard={async () => {
							await api.discardPending(id);
							qc.invalidateQueries({ queryKey: ["settings", id] });
						}}
						onDeploy={() => redeploy.mutate(true)}
					/>
				)
			)}
		</Shell>
	);
}

function Header({ p, onRedeploy, busy }: { p: Project; onRedeploy: () => void; busy: boolean }) {
	const api = useApi();
	// The project names its current deploy by id; its number is in the list.
	const deploys = useQuery({ queryKey: ["deploys", p.id], queryFn: () => api.deploys(p.id), enabled: p.status === "failed" });
	const current = deploys.data?.find((d) => d.id === p.current_deploy_id);
	const step = p.last_deploy?.failed_step;
	const note =
		p.status === "failed"
			? `Last deploy failed${step ? ` at ${STEP_NAME[step]}` : ""}.${current ? ` Production still serves #${current.n}.` : ""}`
			: p.status === "deploying"
				? `Deploying #${p.last_deploy?.n}…`
				: p.plan === "hibernate"
					? "Wakes on the next request in about 1.5 s."
					: `${p.replicas ?? 1} ${p.replicas === 1 || p.replicas == null ? "replica" : "replicas"}, always up.`;
	return (
		<div className="flex flex-wrap items-start gap-4">
			<div className="min-w-0 flex-[1_1_360px]">
				<div className="flex flex-wrap items-center gap-3">
					<h1 className="text-[28px] font-semibold leading-[1.15] tracking-[-0.02em]">{p.name}</h1>
					<StatusLabel status={p.status} pill />
				</div>
				<a
					href={p.url}
					target="_blank"
					rel="noreferrer"
					className="mt-1.5 inline-block font-mono text-[13px] text-[#525252] [overflow-wrap:anywhere] hover:text-foreground"
				>
					{host(p.url)}
				</a>
				<div className="mt-0.5 text-[13px] text-muted-foreground">
					{PLAN_NAME[p.plan]} · {note}
				</div>
			</div>
			<div className="flex items-center gap-2">
				<Button asChild variant="outline">
					<a href={p.url} target="_blank" rel="noreferrer">
						Visit
						<ArrowUpRight aria-hidden="true" />
					</a>
				</Button>
				<Button onClick={onRedeploy} disabled={busy}>
					{busy && <Loader2 aria-hidden="true" className="animate-spin" />}
					Redeploy
				</Button>
			</div>
		</div>
	);
}

export function pendingChanges(pending: Pending): string[] {
	const out: string[] = [];
	if (pending.plan) out.push(`Plan: ${PLAN_NAME[pending.plan]}`);
	if (pending.branch) out.push(`Branch: ${pending.branch}`);
	if (pending.root_dir !== undefined) out.push(`Root: ${pending.root_dir || "/"}`);
	for (const c of pending.env ?? []) out.push(c.remove ? `Remove ${c.key}` : `Variable ${c.key}`);
	for (const [k, v] of Object.entries(pending.connections ?? {})) out.push(v === null ? `Remove connection ${k}` : `Connection ${k}`);
	return out;
}

function StagedBar({
	pending,
	busy,
	onDiscard,
	onDeploy,
}: {
	pending: Pending;
	busy: boolean;
	onDiscard: () => void;
	onDeploy: () => void;
}) {
	const changes = pendingChanges(pending);
	if (!changes.length) return null;
	return (
		<div
			role="region"
			aria-label="Staged changes"
			className="fixed bottom-6 left-1/2 z-40 box-border flex w-[min(640px,calc(100%-32px))] -translate-x-1/2 flex-wrap items-center gap-3 rounded-[14px] bg-[#0a0a0a] py-3 pl-[18px] pr-3 text-white shadow-[0_16px_40px_rgba(0,0,0,.25)]"
		>
			<span className="min-w-0 flex-[1_1_220px]" role="status">
				<b className="font-semibold">{changes.length === 1 ? "1 change waiting" : `${changes.length} changes waiting`}</b>
				<span className="block truncate text-[13px] text-[#a3a3a3]">{changes.join(" · ")}</span>
			</span>
			<Button variant="ghost" className="text-[#d4d4d4] hover:bg-[#262626] hover:text-white" onClick={onDiscard}>
				Discard
			</Button>
			<Button variant="brand" onClick={onDeploy} disabled={busy}>
				{busy && <Loader2 aria-hidden="true" className="animate-spin" />}
				Deploy changes
			</Button>
		</div>
	);
}
