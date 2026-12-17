import { useQuery } from "@tanstack/react-query";
import { GitCommitHorizontal, Plus, Search } from "lucide-react";
import { type ReactNode, useState } from "react";
import { Empty, ErrorState, ProjectTile, StatusLabel } from "@/components/bits";
import { Shell } from "@/components/Shell";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import type { Project } from "@/lib/api";
import { ago, clock, host, mmss, STEP_NAME, usd } from "@/lib/format";
import { POLL_STATUS_MS, useApi, useNow } from "@/lib/hooks";
import { Link } from "@/lib/router";

export function ProjectsPage() {
	const api = useApi();
	const list = useQuery({ queryKey: ["projects"], queryFn: () => api.projects(), refetchInterval: POLL_STATUS_MS });
	const usage = useQuery({ queryKey: ["usage-summary"], queryFn: () => api.usageSummary() });
	const [q, setQ] = useState("");
	const shown = (list.data ?? []).filter((p) => p.name.toLowerCase().includes(q.trim().toLowerCase()));
	const deploying = shown.some((p) => p.status === "deploying");
	const now = useNow(deploying);

	return (
		<Shell tint="white">
			<div className="mx-auto flex max-w-[1180px] flex-col gap-7 px-[max(16px,3vw)] pb-[72px] pt-10">
				<div className="flex flex-wrap items-center gap-3">
					<div className="flex-auto">
						<h1 className="text-[28px] font-semibold leading-[1.15] tracking-[-0.02em]">Projects</h1>
						<div className="mt-1 h-5 text-[13px] text-muted-foreground">
							{list.data &&
								[
									`${list.data.length} ${list.data.length === 1 ? "project" : "projects"}`,
									usage.data?.cost != null && `${usd(usage.data.cost)} this month`,
									"sleeping apps cost nothing",
								]
									.filter(Boolean)
									.join(" · ")}
						</div>
					</div>
					<div className="relative flex-[0_1_260px]">
						<label htmlFor="search" className="sr-only">
							Search projects
						</label>
						<Search aria-hidden="true" className="absolute left-3 top-3.5 size-4 text-muted-foreground" />
						<input
							id="search"
							type="search"
							placeholder="Search"
							value={q}
							onChange={(e) => setQ(e.target.value)}
							className="h-11 w-full rounded-[10px] border border-[#e5e5e5] bg-white pl-9 pr-3 text-base"
						/>
					</div>
					<Button asChild size="lg">
						<Link to="/projects/new">
							<Plus aria-hidden="true" strokeWidth={2.2} />
							New project
						</Link>
					</Button>
				</div>

				{list.isPending ? (
					<Grid>
						{[0, 1, 2, 3].map((i) => (
							<div key={i} aria-hidden="true" className="overflow-hidden rounded-[14px] card-ring">
								<Skeleton className="h-[172px] rounded-none" />
								<div className="flex flex-col gap-2 p-[18px]">
									<Skeleton className="h-5 w-1/3" />
									<Skeleton className="h-4 w-2/3" />
									<Skeleton className="mt-3 h-4 w-full" />
								</div>
							</div>
						))}
						<span className="sr-only" role="status">
							Loading projects
						</span>
					</Grid>
				) : list.isError ? (
					<ErrorState error={list.error} retry={() => list.refetch()} />
				) : list.data.length === 0 ? (
					<Empty>
						<p className="mb-4 text-base text-foreground">No projects yet.</p>
						<p className="mb-5">Import a GitHub repository that holds a blok.json, and it goes live in about 2 minutes.</p>
						<Button asChild variant="brand" size="lg">
							<Link to="/projects/new">New project</Link>
						</Button>
					</Empty>
				) : shown.length === 0 ? (
					<Empty>No project matches “{q}”.</Empty>
				) : (
					<Grid>
						{shown.map((p) => (
							<ProjectCard key={p.id} p={p} now={now} />
						))}
					</Grid>
				)}

				<p className="text-[13px] text-muted-foreground">
					Prefer the terminal? Run{" "}
					<code className="rounded-[5px] bg-[#f5f5f5] px-1.5 py-0.5 font-mono text-foreground">blokctl cloud deploy</code>{" "}
					in your project.
				</p>
			</div>
		</Shell>
	);
}

function Grid({ children }: { children: ReactNode }) {
	return <div className="grid grid-cols-[repeat(auto-fill,minmax(min(100%,340px),1fr))] gap-5">{children}</div>;
}

function note(p: Project, now: number): { text: string; color: string } {
	const d = p.last_deploy;
	if (p.status === "deploying" && d)
		return {
			text: `${d.status === "starting" ? "Starting" : "Building"} · ${mmss((now - Date.parse(d.created_at)) / 1000)}`,
			color: "text-[#1d4ed8]",
		};
	if (p.status === "failed")
		return { text: `Last deploy failed${d?.failed_step ? ` at ${STEP_NAME[d.failed_step]}` : ""}`, color: "text-[#b91c1c]" };
	if (p.plan === "hibernate")
		return {
			text: p.next_wake_at ? `Hibernate · wakes at ${clock(p.next_wake_at)}` : "Hibernate",
			color: "text-muted-foreground",
		};
	const r = p.replicas ?? 1;
	return { text: `Always-on · ${r} ${r === 1 ? "replica" : "replicas"}`, color: "text-muted-foreground" };
}

function ProjectCard({ p, now }: { p: Project; now: number }) {
	const n = note(p, now);
	const d = p.last_deploy;
	return (
		<Link
			to={`/projects/${p.id}`}
			className="flex flex-col overflow-hidden rounded-[14px] bg-white card-ring transition-shadow hover:shadow-[0_0_0_1px_#d4d4d4,0_12px_32px_rgba(0,0,0,.08)]"
		>
			<ProjectTile
				className="h-[172px]"
				triggers={p.triggers}
				error={p.status === "failed" ? (d?.failed_step ? `failed at ${STEP_NAME[d.failed_step]}` : "deploy failed") : null}
			/>
			<div className="flex flex-col gap-1.5 px-[18px] pb-[18px] pt-4">
				<div className="flex items-center gap-2.5">
					<span className="min-w-0 flex-1 truncate text-base font-semibold">{p.name}</span>
					<StatusLabel status={p.status} />
				</div>
				<div className="truncate font-mono text-[13px] text-muted-foreground">{host(p.url)}</div>
				<div className="mt-2 flex items-center gap-2 border-t border-[#f0f0f0] pt-3 text-[13px] text-[#525252]">
					<GitCommitHorizontal aria-hidden="true" className="size-3.5 flex-none text-[#a3a3a3]" />
					<span className="min-w-0 flex-1 truncate">{d?.message ?? "No deploys yet"}</span>
					{d && <span className="flex-none text-muted-foreground">{ago(d.created_at, now)}</span>}
				</div>
				<div className={`text-[13px] ${n.color}`}>{n.text}</div>
			</div>
		</Link>
	);
}
