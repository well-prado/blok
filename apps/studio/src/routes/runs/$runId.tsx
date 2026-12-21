import { Breadcrumbs } from "@/components/layout/Breadcrumbs";
import { PageAccessories } from "@/components/layout/PageAccessories";
import { PageHeader } from "@/components/layout/PageHeader";
import { DurationBadge } from "@/components/shared/DurationBadge";
import { EmptyState } from "@/components/shared/EmptyState";
import { ExportMenu } from "@/components/shared/ExportMenu";
import { ShortcutKey } from "@/components/shared/ShortcutKey";
import { StatusBadge } from "@/components/shared/StatusBadge";
import { TagEditor } from "@/components/shared/TagEditor";
import { ActiveStepPanel } from "@/components/trace/ActiveStepPanel";
import { EventLog } from "@/components/trace/EventLog";
import { ExplainError } from "@/components/trace/ExplainError";
import { Inspector } from "@/components/trace/Inspector";
import { LogViewer } from "@/components/trace/LogViewer";
import { RequestBuilder } from "@/components/trace/RequestBuilder";
import { StepRail } from "@/components/trace/StepRail";
import { SpanTree } from "@/components/trace/SpanTree";
import { TraceGraph } from "@/components/trace/TraceGraph";
import { useRunDetail, useSubRuns, useTraceStream } from "@/hooks/useRunDetail";
import { useShortcut } from "@/hooks/useShortcuts";
import { abandonRun, exportRunCsv, exportRunJson, fetchRuns, replayRun } from "@/lib/api";
import { formatTimestamp } from "@/lib/formatters";
import { cn } from "@/lib/utils";
import { Link, createFileRoute, useNavigate } from "@tanstack/react-router";
import { Activity, Ban, GitBranch, Loader2, RotateCcw, Send } from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";

/**
 * Run-detail · 3-pane operator layout (Direction A · Phase 1).
 *
 * StepRail (240px) | center pane (fluid) | Inspector (320px).
 *
 * The center pane swaps modes via 1-5 (active-step / graph / logs /
 * events / replay) without rebuilding the rail or inspector — the
 * spatial frame stays stable, which is the whole point of moving away
 * from the previous tabs+drawer layout.
 *
 * Default mode = "step" (active-step view). Step selection: defaults
 * to the failed node if any, otherwise the running one, otherwise the
 * first node — so the inspector always has something to render.
 */
export const Route = createFileRoute("/runs/$runId")({
	component: RunTracePage,
});

type Mode = "step" | "graph" | "logs" | "events" | "spans" | "request";

function RunTracePage() {
	const { runId } = Route.useParams();
	const navigate = useNavigate();
	const { data, isLoading, error, refetch } = useRunDetail(runId);
	const [activeStepId, setActiveStepId] = useState<string | null>(null);
	const [mode, setMode] = useState<Mode>("step");
	const [replaying, setReplaying] = useState(false);
	const [replayError, setReplayError] = useState<string | null>(null);

	// SSE
	useTraceStream(runId);
	// Tier 2 sub-workflow lineage — fetch this run's children (if any).
	const { data: subRuns } = useSubRuns(runId);

	// Default-select a step so the rail + inspector are never empty when
	// the run has any nodes. Priority: failed > running > first.
	useEffect(() => {
		if (activeStepId || !data || data.nodes.length === 0) return;
		const failed = data.nodes.find((n) => n.status === "failed");
		const running = data.nodes.find((n) => n.status === "running");
		const first = data.nodes.slice().sort((a, b) => a.stepIndex - b.stepIndex)[0];
		const target = failed ?? running ?? first;
		if (target) setActiveStepId(target.id);
	}, [data, activeStepId]);

	// Keyboard nav (Modes)
	useShortcut("alt+1", () => setMode("step"), { description: "Active step pane" });
	useShortcut("alt+2", () => setMode("graph"), { description: "Graph pane" });
	useShortcut("alt+3", () => setMode("logs"), { description: "Logs pane" });
	useShortcut("alt+4", () => setMode("events"), { description: "Events pane" });
	useShortcut("alt+5", () => setMode("spans"), { description: "Spans pane" });
	useShortcut(
		"alt+6",
		() => {
			if (data?.run.triggerType === "http") setMode("request");
		},
		{ description: "Request pane" },
	);
	useShortcut("escape", () => setMode("step"), { description: "Back to Active step" });

	// Keyboard nav (Step selection)
	useShortcut(
		"j",
		(e) => {
			if (!data) return;
			e.preventDefault();
			const sorted = data.nodes.slice().sort((a, b) => a.stepIndex - b.stepIndex);
			if (sorted.length === 0) return;
			const idx = sorted.findIndex((n) => n.id === activeStepId);
			const nextIdx = Math.min(idx + 1, sorted.length - 1);
			const target = sorted[nextIdx];
			if (target) setActiveStepId(target.id);
		},
		{ description: "Next step" },
	);

	useShortcut(
		"k",
		(e) => {
			if (!data) return;
			e.preventDefault();
			const sorted = data.nodes.slice().sort((a, b) => a.stepIndex - b.stepIndex);
			if (sorted.length === 0) return;
			const idx = sorted.findIndex((n) => n.id === activeStepId);
			const nextIdx = Math.max(idx - 1, 0);
			const target = sorted[nextIdx];
			if (target) setActiveStepId(target.id);
		},
		{ description: "Previous step" },
	);

	// Keyboard nav (Direct step jump)
	const jumpToStep = useCallback(
		(index: number) => {
			if (!data) return;
			const sorted = data.nodes.slice().sort((a, b) => a.stepIndex - b.stepIndex);
			const target = sorted[index];
			if (target) setActiveStepId(target.id);
		},
		[data],
	);

	useShortcut("1", () => jumpToStep(0), { description: "Jump to step 1" });
	useShortcut("2", () => jumpToStep(1), { description: "Jump to step 2" });
	useShortcut("3", () => jumpToStep(2), { description: "Jump to step 3" });
	useShortcut("4", () => jumpToStep(3), { description: "Jump to step 4" });
	useShortcut("5", () => jumpToStep(4), { description: "Jump to step 5" });
	useShortcut("6", () => jumpToStep(5), { description: "Jump to step 6" });
	useShortcut("7", () => jumpToStep(6), { description: "Jump to step 7" });
	useShortcut("8", () => jumpToStep(7), { description: "Jump to step 8" });
	useShortcut("9", () => jumpToStep(8), { description: "Jump to step 9" });

	// Keyboard nav (Run navigation & actions)
	useShortcut(
		"[",
		async () => {
			if (!data) return;
			const res = await fetchRuns({ workflow: data.run.workflowName, limit: 100 });
			const idx = res.runs.findIndex((r) => r.id === runId);
			if (idx >= 0 && idx < res.runs.length - 1) {
				navigate({ to: "/runs/$runId", params: { runId: (res.runs[idx + 1] as { id: string }).id } });
			}
		},
		{ description: "Previous run" },
	);

	useShortcut(
		"]",
		async () => {
			if (!data) return;
			const res = await fetchRuns({ workflow: data.run.workflowName, limit: 100 });
			const idx = res.runs.findIndex((r) => r.id === runId);
			if (idx > 0) {
				navigate({ to: "/runs/$runId", params: { runId: (res.runs[idx - 1] as { id: string }).id } });
			}
		},
		{ description: "Next run" },
	);

	useShortcut(
		"y",
		() => {
			navigator.clipboard.writeText(runId);
		},
		{ description: "Copy Run ID" },
	);

	const activeNode = useMemo(() => {
		if (!data || !activeStepId) return null;
		return data.nodes.find((n) => n.id === activeStepId) || null;
	}, [data, activeStepId]);

	const nodeNames = useMemo(() => {
		if (!data) return [];
		return [...new Set(data.nodes.map((n) => n.nodeName))];
	}, [data]);

	const triggerParts = useMemo(() => {
		if (!data) return { method: "GET", path: "/" };
		const parts = data.run.triggerSummary.split(" ");
		return { method: parts[0] || "GET", path: parts[1] || "/" };
	}, [data]);

	const handleReplay = async () => {
		if (!data || replaying) return;
		setReplaying(true);
		setReplayError(null);
		try {
			const result = await replayRun(runId);
			navigate({ to: "/runs/$runId", params: { runId: result.newRunId } });
		} catch (err) {
			setReplayError(err instanceof Error ? err.message : "Replay failed");
		} finally {
			setReplaying(false);
		}
	};

	const handleAbandon = async () => {
		const reason = window.prompt("Why is this run given up? (recorded with your name)");
		if (!reason?.trim()) return;
		setReplayError(null);
		try {
			await abandonRun(runId, reason.trim());
			await refetch();
		} catch (err) {
			setReplayError(err instanceof Error ? err.message : "Abandon failed");
		}
	};
	const canAbandon = data?.run.status === "stuck" || data?.run.status === "failed";

	const isFinished =
		data?.run.status === "completed" || data?.run.status === "failed" || data?.run.status === "cancelled";
	const isHttpTrigger = data?.run.triggerType === "http";

	useShortcut(
		"r",
		() => {
			if (isFinished && isHttpTrigger) {
				handleReplay();
			}
		},
		{ description: "Replay this run" },
	);

	if (isLoading) {
		return (
			<div className="flex items-center justify-center h-full">
				<Loader2 className="w-6 h-6 text-zinc-500 animate-spin" />
			</div>
		);
	}

	if (error || !data) {
		return (
			<div className="p-6">
				<EmptyState
					icon={<Activity className="w-12 h-12" />}
					title="Run not found"
					description={`No run with ID "${runId}" was found.`}
				/>
			</div>
		);
	}

	const { run, nodes, logs } = data;

	const modes: { key: Mode; label: string; show: boolean }[] = [
		{ key: "step", label: "Active step", show: true },
		{ key: "graph", label: "Graph", show: true },
		{ key: "logs", label: "Logs", show: true },
		{ key: "events", label: "Events", show: true },
		{ key: "spans", label: "Spans", show: true },
		{ key: "request", label: "Replay", show: isHttpTrigger },
	];

	return (
		<div className="h-full flex flex-col">
			{/* Header */}
			<div className="shrink-0 border-b border-zinc-800 bg-canvas/60 px-4 py-3">
				<PageHeader className="items-center mb-1 gap-3 sm:flex-row sm:items-center">
					<div className="flex items-center gap-3">
						<Breadcrumbs
							segments={[
								{ label: run.workflowName, to: "/workflows/$name", params: { name: run.workflowName } },
								{ label: run.id.slice(0, 12) },
							]}
						/>
						<StatusBadge status={run.status} />
						<DurationBadge
							ms={run.status === "running" || run.status === "paused" ? run.startedAt : run.durationMs}
							running={run.status === "running" || run.status === "paused"}
						/>
						{run.replayOf && (
							<Link
								to="/runs/$runId"
								params={{ runId: run.replayOf }}
								className="flex items-center gap-1 px-1.5 py-0.5 rounded text-[10px] font-mono uppercase tracking-wide bg-raised text-zinc-400 hover:text-zinc-100 hover:bg-hover transition-colors"
								title={`Replay of run ${run.replayOf}`}
							>
								<RotateCcw className="w-2.5 h-2.5" />
								replay of {run.replayOf.slice(0, 8)}
							</Link>
						)}
						{run.parentRunId && (
							<Link
								to="/runs/$runId"
								params={{ runId: run.parentRunId }}
								className="flex items-center gap-1 px-1.5 py-0.5 rounded text-[10px] font-mono uppercase tracking-wide bg-raised text-zinc-400 hover:text-zinc-100 hover:bg-hover transition-colors"
								title={`Called from run ${run.parentRunId}`}
							>
								<GitBranch className="w-2.5 h-2.5" />
								called from {run.parentRunId.slice(0, 8)}
							</Link>
						)}
					</div>
					<PageAccessories className="ml-auto">
						{canAbandon && (
							<button
								type="button"
								onClick={handleAbandon}
								className="flex items-center gap-1.5 px-2.5 py-1 rounded-md text-xs font-medium transition-colors bg-raised text-zinc-300 hover:bg-hover hover:text-zinc-100"
								title="Give up on this run, with a reason"
							>
								<Ban className="w-3 h-3" />
								Abandon
							</button>
						)}
						{isFinished && isHttpTrigger && (
							<button
								type="button"
								onClick={handleReplay}
								disabled={replaying}
								className={cn(
									"flex items-center gap-1.5 px-2.5 py-1 rounded-md text-xs font-medium transition-colors",
									replaying
										? "bg-raised text-zinc-500 cursor-not-allowed"
										: "bg-raised text-zinc-300 hover:bg-hover hover:text-zinc-100",
								)}
								title="Replay this run with the same request"
							>
								{replaying ? <Loader2 className="w-3 h-3 animate-spin" /> : <RotateCcw className="w-3 h-3" />}
								Replay
							</button>
						)}
						{isHttpTrigger && (
							<button
								type="button"
								onClick={() => setMode("request")}
								className={cn(
									"flex items-center gap-1.5 px-2.5 py-1 rounded-md text-xs font-medium transition-colors",
									mode === "request"
										? "bg-blok-green-500/15 text-blok-green-500"
										: "bg-raised text-zinc-300 hover:bg-hover hover:text-zinc-100",
								)}
								title="Open request builder"
							>
								<Send className="w-3 h-3" />
								Request
							</button>
						)}
						{run.status === "failed" && run.error && <ExplainError runId={runId} />}
						<ExportMenu onExportJson={() => exportRunJson(runId)} onExportCsv={() => exportRunCsv(runId)} />
					</PageAccessories>
				</PageHeader>

				<div className="flex items-center gap-4 text-xs text-zinc-500 ml-9">
					<span>
						Trigger: <span className="text-zinc-400 font-mono">{run.triggerSummary}</span>
					</span>
					<span>
						Started: <span className="text-zinc-400">{formatTimestamp(run.startedAt)}</span>
					</span>
					<span>
						Nodes:{" "}
						<span className="text-zinc-400">
							{run.completedNodes}/{run.nodeCount}
						</span>
					</span>
					{replayError && <span className="text-red-400">{replayError}</span>}
				</div>
				<div className="ml-9 mt-1">
					<TagEditor runId={run.id} tags={run.tags || []} />
				</div>
				{subRuns && subRuns.length > 0 && (
					<div className="ml-9 mt-2 flex items-center gap-2 text-[11px] text-zinc-500 flex-wrap">
						<span className="flex items-center gap-1 uppercase tracking-wide font-semibold text-zinc-500">
							<GitBranch className="w-3 h-3" />
							sub-runs ({subRuns.length})
						</span>
						{subRuns.map((sub) => (
							<Link
								key={sub.id}
								to="/runs/$runId"
								params={{ runId: sub.id }}
								className="flex items-center gap-1.5 px-1.5 py-0.5 rounded font-mono bg-raised hover:bg-hover text-zinc-400 hover:text-zinc-100 transition-colors"
								title={`${sub.workflowName} · ${sub.status}`}
							>
								<span
									className={cn(
										"w-1.5 h-1.5 rounded-full shrink-0",
										sub.status === "completed" && "bg-green-500",
										sub.status === "failed" && "bg-red-500",
										sub.status === "running" && "bg-blue-500 animate-pulse",
										sub.status === "cancelled" && "bg-zinc-500",
										sub.status === "pending" && "bg-zinc-600",
									)}
								/>
								{sub.workflowName}
								<span className="text-zinc-600">{sub.id.slice(0, 8)}</span>
							</Link>
						))}
					</div>
				)}
			</div>

			{/* 3-pane shell */}
			<div className="flex-1 grid grid-cols-[240px_minmax(0,1fr)_320px] overflow-hidden">
				{/* Left: step rail */}
				<StepRail nodes={nodes} activeStepId={activeStepId} onSelect={setActiveStepId} />

				{/* Center: mode-switched content */}
				<main className="flex flex-col overflow-hidden bg-canvas">
					{/* Mode tab strip — sticky so it never scrolls away */}
					<nav className="flex gap-0 border-b border-zinc-800 px-4 sticky top-0 bg-canvas z-10">
						{modes
							.filter((m) => m.show)
							.map((m, i) => (
								<button
									type="button"
									key={m.key}
									onClick={() => setMode(m.key)}
									className={cn(
										"px-3 py-2 text-sm font-medium transition-colors border-b-2 -mb-px flex items-center gap-1.5",
										mode === m.key
											? "border-blok-green-500 text-zinc-100"
											: "border-transparent text-zinc-500 hover:text-zinc-300",
									)}
								>
									{m.label}
									<ShortcutKey
										shortcut={`alt+${i + 1}`}
										className="font-mono text-[9.5px] px-1 py-px bg-raised border-zinc-800"
									/>
								</button>
							))}
					</nav>

					{/* Mode content */}
					<div className="flex-1 overflow-y-auto">
						{mode === "step" &&
							(activeNode ? (
								<ActiveStepPanel node={activeNode} logs={logs} totalSteps={nodes.length} />
							) : (
								<div className="p-8 text-sm text-zinc-500">No step selected.</div>
							))}
						{mode === "graph" && (
							<div className="p-4 h-full">
								<TraceGraph run={run} nodes={nodes} selectedNodeId={activeStepId} onSelectNode={setActiveStepId} />
							</div>
						)}
						{mode === "logs" && (
							<div className="h-full">
								<LogViewer logs={logs} nodeNames={nodeNames} />
							</div>
						)}
						{mode === "events" && (
							<div className="p-4">
								<EventLog runId={runId} />
							</div>
						)}
						{mode === "spans" && <SpanTree runId={runId} />}
						{mode === "request" && (
							<RequestBuilder
								defaultMethod={triggerParts.method}
								defaultPath={triggerParts.path}
								onClose={() => setMode("step")}
							/>
						)}
					</div>
				</main>

				{/* Right: inspector — wire metrics + live tail */}
				<Inspector node={activeNode} logs={logs} />
			</div>
		</div>
	);
}
