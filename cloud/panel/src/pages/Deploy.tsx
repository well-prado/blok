import { useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowUpRight, Check, Loader2, X } from "lucide-react";
import { useEffect, useState } from "react";
import { ErrorState, ProjectTile } from "@/components/bits";
import { buildColor, LEVEL_COLOR, LogPanel } from "@/components/LogPanel";
import { Shell } from "@/components/Shell";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import type { Deploy, Phase, Plan } from "@/lib/api";
import { clock, host, mmss, STEP_NAME, span, took } from "@/lib/format";
import { chunkLines, POLL_STATUS_MS, useApi, useLogStream, useNow } from "@/lib/hooks";
import { Link } from "@/lib/router";
import { cn } from "@/lib/utils";

const OPEN = new Set(["queued", "building", "starting"]);

export function DeployPage({ id }: { id: string }) {
	const api = useApi();
	const qc = useQueryClient();
	const dq = useQuery({
		queryKey: ["deploy", id],
		queryFn: () => api.deploy(id),
		refetchInterval: (q) => (q.state.data && !OPEN.has(q.state.data.status) ? false : POLL_STATUS_MS),
	});
	const d = dq.data;
	// The plan comes with the deploy's settings; the project has it too.
	const pq = useQuery({ queryKey: ["project", d?.project_id], queryFn: () => api.project(d?.project_id as string), enabled: !!d && !d.settings?.plan });
	const plan: Plan = d?.settings?.plan ?? pq.data?.plan ?? "hibernate";
	const [tab, setTab] = useState("build");
	const build = useLogStream(`build:${id}`, 0, async (after) => chunkLines(await api.deployLogs(id, after), after));
	const runtime = useLogStream(
		`runtime:${d?.project_id}`,
		"",
		tab === "runtime" && d ? (after) => api.runtimeLogs(d.project_id, { q: "", level: "all", after }) : null,
	);
	const working = !!d && OPEN.has(d.status);
	const now = useNow(working);

	// The build log ends before the next status poll: read the outcome now.
	useEffect(() => {
		if (build.done) qc.invalidateQueries({ queryKey: ["deploy", id] });
	}, [build.done, id, qc]);
	useEffect(() => {
		if (d && !OPEN.has(d.status)) qc.invalidateQueries({ queryKey: ["projects"] });
	}, [d?.status, d, qc]);

	return (
		<Shell project={d ? { id: d.project_id, name: d.project_name } : undefined}>
			<div className="mx-auto flex max-w-[1120px] flex-col gap-5 px-[max(16px,3vw)] pb-[72px] pt-8">
				{dq.isPending ? (
					<div aria-busy="true" aria-label="Loading the deploy" className="flex flex-col gap-5 rounded-2xl bg-white p-7 card-ring">
						<Skeleton className="h-4 w-48" />
						<Skeleton className="h-8 w-72" />
						<Skeleton className="h-1.5 w-full" />
						<div className="grid grid-cols-3 gap-3">
							<Skeleton className="h-10" />
							<Skeleton className="h-10" />
							<Skeleton className="h-10" />
						</div>
					</div>
				) : dq.isError ? (
					<ErrorState error={dq.error} retry={() => dq.refetch()} />
				) : d && d.status === "failed" ? (
					<Failed d={d} plan={plan} />
				) : d && working ? (
					<Progress d={d} plan={plan} now={now} />
				) : (
					d && <Live d={d} />
				)}

				<LogPanel
						label={tab === "build" ? "Build log" : "Runtime log"}
						bar={
							<>
								<div role="group" aria-label="Logs" className="flex gap-1">
									{[
										["build", "Build"],
										["runtime", "Runtime"],
									].map(([v, l]) => (
										<button
											key={v}
											type="button"
											aria-pressed={tab === v}
											onClick={() => setTab(v as string)}
											className={cn(
												"h-9 cursor-pointer rounded-lg px-3 font-medium",
												tab === v ? "bg-[#262626] text-[#f5f5f5]" : "text-[#a3a3a3] hover:text-[#f5f5f5]",
											)}
										>
											{l}
										</button>
									))}
								</div>
								<span className="ml-auto inline-flex items-center gap-2 pr-1.5">
									<span
										aria-hidden="true"
										className={cn("size-[7px] rounded-full", tab === "build" && build.done ? "bg-[#737373]" : "bg-[#22c55e]")}
									/>
									{tab === "build"
										? build.done
											? `${build.lines.length} lines · finished`
											: "Streaming"
										: runtime.loaded && !runtime.lines.length
										? "No replica awake"
										: "Following"}
								</span>
							</>
						}
						cursor={tab === "build" && !build.done && build.loaded}
						empty={
							(tab === "build" ? build : runtime).error ? (
								`Could not read the log: ${(tab === "build" ? build : runtime).error?.message}. Retrying.`
							) : (tab === "build" ? build : runtime).loaded ? (
								tab === "runtime" ? "No lines. An app on Hibernate logs only while a request or a cron keeps it awake." : "No lines yet."
							) : (
								"Loading…"
							)
						}
						rows={
							tab === "build"
								? build.lines.map((l, i) => ({ key: String(i), text: l, color: buildColor(l) }))
								: runtime.lines.map((l, i) => ({
										key: String(i),
										time: clock(l.t, true),
										level: { label: l.level.toUpperCase(), color: LEVEL_COLOR[l.level] ?? "#a3a3a3" },
										source: l.source,
										text: l.text,
										color: l.source === "host" ? "#a3a3a3" : "#e5e5e5",
										highlight: l.level === "error",
									}))
						}
					/>
			</div>
		</Shell>
	);
}

// Measured in azure.md §8: image ~80 s, cold start ~3 s (Express) or ~31 s (standard).
const EXPECTED = (d: Deploy, plan: Plan) => ({
	build: d.phases[0]?.status === "skipped" ? 0 : 65,
	// Measured on Azure on 2026-12-17 (azure.md §8): a deploy's start is the database, the
	// release PUT and the health check, not the 3 s cold start of a sleeping app.
	start: d.kind === "rollback" ? (plan === "always_on" ? 55 : 30) : plan === "always_on" ? 80 : 45,
	live: 1,
});

function stepSub(d: Deploy, p: Phase, plan: Plan) {
	if (p.name === "build")
		return p.status === "skipped" ? "Same image, nothing to build" : "Image · about 65 s";
	if (p.name === "start") {
		if (d.kind === "rollback")
			return plan === "always_on" ? "Reactivate the revision · about 55 s" : "Serve the earlier image · about 30 s";
		return `Database, secrets, health check · about ${plan === "always_on" ? 80 : 45} s`;
	}
	return "Your URL answers";
}

function Progress({ d, plan, now }: { d: Deploy; plan: Plan; now: number }) {
	const exp = EXPECTED(d, plan);
	const total = exp.build + exp.start + exp.live;
	let done = 0;
	for (const p of d.phases) {
		const w = exp[p.name];
		if (p.status === "done" || p.status === "skipped") done += w;
		else if (p.status === "running" && p.started_at) done += Math.min(w * 0.95, (now - Date.parse(p.started_at)) / 1000);
	}
	const pct = Math.min(99, Math.round((done / total) * 100));
	const running = d.phases.find((p) => p.status === "running")?.name;
	const headline =
		d.kind === "rollback"
			? d.rollback_of
				? `Rolling back to #${d.rollback_of}`
				: "Rolling back"
			: running === "start"
				? `Starting ${d.project_name}`
				: running === "live"
					? "Going live"
					: d.status === "queued"
						? `Queued: ${d.project_name}`
						: `Building ${d.project_name}`;

	return (
		<section className="flex flex-col gap-[22px] rounded-2xl bg-white p-7 card-ring">
			<div className="flex flex-wrap items-end gap-4">
				<div className="flex-[1_1_300px]">
					<div className="text-muted-foreground">
						Deploy #{d.n} · <span className="font-mono text-[13px]">{d.sha}</span>
						{d.branch && ` on ${d.branch}`}
					</div>
					<h1 className="mt-1 text-[30px] font-semibold leading-[1.15] tracking-[-0.02em]">{headline}</h1>
				</div>
				<div className="font-mono text-[28px] font-medium tabular-nums" aria-label="Elapsed">
					{mmss((now - Date.parse(d.created_at)) / 1000)}
				</div>
			</div>
			<div
				role="progressbar"
				aria-label="Deploy progress"
				aria-valuenow={pct}
				aria-valuemin={0}
				aria-valuemax={100}
				className="h-1.5 overflow-hidden rounded-full bg-[#f0f0f0]"
			>
				<div className="h-full rounded-full bg-blok transition-[width] duration-300" style={{ width: `${pct}%` }} />
			</div>
			<Steps d={d} plan={plan} />
		</section>
	);
}

function Steps({ d, plan }: { d: Deploy; plan: Plan }) {
	return (
		<ol className="grid grid-cols-3 gap-3">
			{d.phases.map((p) => {
				const done = p.status === "done" || p.status === "skipped";
				const busy = p.status === "running";
				const failed = p.status === "failed";
				return (
					<li key={p.name} className="flex items-start gap-2.5">
						<span
							className={cn(
								"grid size-6 flex-none place-items-center rounded-full",
								done ? "bg-blok text-blok-ink" : busy ? "bg-[#1d4ed8] text-white" : failed ? "bg-[#dc2626] text-white" : "bg-[#f0f0f0]",
							)}
						>
							{done && <Check aria-hidden="true" className="size-[13px]" strokeWidth={3.2} />}
							{busy && <Loader2 aria-hidden="true" className="size-[13px] animate-spin" strokeWidth={3.2} />}
							{failed && <X aria-hidden="true" className="size-[13px]" strokeWidth={3.2} />}
						</span>
						<span className="min-w-0">
							<span className={cn("block font-semibold", done || busy || failed ? "text-foreground" : "text-[#8a8a8a]")}>
								{p.name === "build" ? "Build" : p.name === "start" ? "Start" : "Live"}
								<span className="sr-only">
									{" "}
									({done ? "done" : busy ? "in progress" : failed ? "failed" : "waiting"})
								</span>
							</span>
							<span className="block text-[13px] text-muted-foreground">{stepSub(d, p, plan)}</span>
						</span>
					</li>
				);
			})}
		</ol>
	);
}

function Live({ d }: { d: Deploy }) {
	const phase = (name: Phase["name"]) => d.phases.find((p) => p.name === name);
	const secs = (name: Phase["name"]) => span(phase(name)?.started_at ?? null, phase(name)?.finished_at ?? null);
	const built = phase("build")?.status === "skipped" ? null : secs("build");
	const started = secs("start");
	const total = span(d.created_at, d.finished_at);
	const stats = [
		["Built", built == null ? "—" : took(built)],
		["Started", started == null ? "—" : took(started)],
		["Total", total == null ? "—" : took(total)],
	];
	const superseded = d.status === "superseded";
	return (
		<section className="flex flex-wrap overflow-hidden rounded-2xl bg-white card-ring">
			<ProjectTile className="min-h-[260px] flex-[1_1_360px] justify-center" />
			<div className="flex flex-[1.2_1_380px] flex-col justify-center gap-4 p-8">
				<span className={cn("inline-flex items-center gap-2 font-medium", superseded ? "text-muted-foreground" : "text-[#15803d]")}>
					<span aria-hidden="true" className={cn("size-2 rounded-full", superseded ? "bg-[#a3a3a3]" : "bg-[#22c55e]")} />
					{superseded ? "Replaced by a later deploy" : "Live"}
				</span>
				<h1 className="text-[32px] font-semibold leading-[1.1] tracking-[-0.02em]">
					{superseded ? `Deploy #${d.n}` : `${d.project_name} is live`}
				</h1>
				<a
					href={d.url}
					target="_blank"
					rel="noreferrer"
					className="font-mono text-sm text-[#404040] underline decoration-[#d4d4d4] underline-offset-4 [overflow-wrap:anywhere]"
				>
					{host(d.url)}
				</a>
				<dl className="grid grid-cols-3 gap-3 border-y border-[#f0f0f0] py-3.5">
					{stats.map(([k, v]) => (
						<div key={k}>
							<dt className="text-[13px] text-muted-foreground">{k}</dt>
							<dd className="text-xl font-semibold">{v}</dd>
						</div>
					))}
				</dl>
				<div className="flex flex-wrap gap-2.5">
					<Button asChild variant="brand" size="lg">
						<a href={d.url} target="_blank" rel="noreferrer">
							Visit
							<ArrowUpRight aria-hidden="true" />
						</a>
					</Button>
					<Button asChild size="lg">
						<Link to={`/projects/${d.project_id}`}>Open project</Link>
					</Button>
				</div>
			</div>
		</section>
	);
}

function Failed({ d, plan }: { d: Deploy; plan: Plan }) {
	return (
		<section className="flex flex-col gap-4 rounded-2xl bg-white p-7 shadow-[0_0_0_1px_#fecaca]">
			<div>
				<div className="text-muted-foreground">
					Deploy #{d.n} · <span className="font-mono text-[13px]">{d.sha}</span>
					{d.branch && ` on ${d.branch}`}
				</div>
				<h1 className="mt-1 text-[30px] font-semibold leading-[1.15] tracking-[-0.02em] text-[#b91c1c]">
					Deploy #{d.n} failed{d.failed_step ? ` at ${STEP_NAME[d.failed_step]}` : ""}
				</h1>
				<p className="mt-1 text-[#404040]">
					The build log below says why. Production keeps serving the last deploy that went live.
				</p>
			</div>
			<Steps d={d} plan={plan} />
			<div className="flex flex-wrap gap-2.5">
				<Button asChild size="lg">
					<Link to={`/projects/${d.project_id}`}>Open project</Link>
				</Button>
			</div>
		</section>
	);
}
