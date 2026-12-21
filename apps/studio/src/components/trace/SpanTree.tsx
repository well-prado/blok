import { formatDuration } from "@/lib/formatters";
import {
	type SpanNode,
	type TraceNode,
	type TraceSpanRow,
	type TraceView,
	buildSpanTree,
	buildTraceTree,
	traceLeavesRun,
} from "@/lib/spanTree";
import { cn } from "@/lib/utils";
import { useQuery } from "@tanstack/react-query";
import { useState } from "react";

interface SpansAnswer {
	spans: TraceSpanRow[];
	trace: TraceView | null;
}

async function fetchSpans(runId: string): Promise<SpansAnswer> {
	const res = await fetch(`/__blok/api/runs/${encodeURIComponent(runId)}/spans`, {
		headers: { Accept: "application/json" },
	});
	if (!res.ok) throw new Error(`spans: ${res.status}`);
	const body = (await res.json()) as { spans?: TraceSpanRow[]; trace?: TraceView | null };
	return { spans: body.spans ?? [], trace: body.trace ?? null };
}

/** A run's spans as a tree: sub-workflow calls open and close, each under its own step. */
export function SpanTree({ runId }: { runId: string }) {
	const { data, isLoading, error } = useQuery({
		queryKey: ["run", runId, "spans"],
		queryFn: () => fetchSpans(runId),
		enabled: !!runId,
	});
	if (isLoading) return <div className="p-4 text-sm text-zinc-500">Loading spans…</div>;
	if (error) return <div className="p-4 text-sm text-red-400">Could not load spans.</div>;
	// A trace that left this run (an outside service, another BLOK run) is drawn whole.
	if (traceLeavesRun(data?.trace)) return <TraceTreeView trace={data?.trace ?? null} />;
	return <SpanTreeView rows={data?.spans ?? []} />;
}

/** The run's whole trace as one tree: BLOK runs and steps, and outside services' spans. */
export function TraceTreeView({ trace }: { trace: TraceView | null }) {
	const tree = buildTraceTree(trace?.spans ?? []);
	if (tree.length === 0) return <div className="p-4 text-sm text-zinc-500">No spans recorded for this run.</div>;
	return (
		<ul className="p-2 text-xs" aria-label="Trace">
			{tree.map((node) => (
				<TraceRow key={node.span.spanId} node={node} depth={0} />
			))}
		</ul>
	);
}

function TraceRow({ node, depth }: { node: TraceNode; depth: number }) {
	const [open, setOpen] = useState(true);
	const { span } = node;
	const hasChildren = node.children.length > 0;
	return (
		<li>
			<div
				className="flex items-center gap-2 rounded px-2 py-1 hover:bg-zinc-800/50"
				style={{ paddingLeft: `${depth * 16 + 8}px` }}
			>
				{hasChildren ? (
					<button
						type="button"
						aria-expanded={open}
						aria-label={`${open ? "Close" : "Open"} ${span.name}`}
						onClick={() => setOpen((o) => !o)}
						className="w-4 text-zinc-500 hover:text-zinc-200"
					>
						{open ? "\u25BE" : "\u25B8"}
					</button>
				) : (
					<span className="w-4" aria-hidden="true" />
				)}
				<span className={cn("w-2 h-2 rounded-full shrink-0", span.ok ? "bg-green-500" : "bg-red-500")} aria-hidden="true" />
				<span className={cn("font-mono", span.kind === "run" ? "text-zinc-100 font-semibold" : "text-zinc-200")}>
					{span.name}
				</span>
				{span.external ? (
					<span className="rounded bg-sky-900/60 px-1 text-sky-300" title="Sent by an outside service over OTLP">
						{span.service ?? "external"}
					</span>
				) : null}
				{span.error ? <span className="text-red-400 truncate">{span.error}</span> : null}
				<span className="ml-auto font-mono text-zinc-500">{formatDuration(span.durationMs)}</span>
			</div>
			{hasChildren && open && (
				<ul>
					{node.children.map((child) => (
						<TraceRow key={child.span.spanId} node={child} depth={depth + 1} />
					))}
				</ul>
			)}
		</li>
	);
}

export function SpanTreeView({ rows }: { rows: TraceSpanRow[] }) {
	const tree = buildSpanTree(rows.map((r) => r.span));
	if (tree.length === 0) return <div className="p-4 text-sm text-zinc-500">No spans recorded for this run.</div>;
	return (
		<ul className="p-2 text-xs" aria-label="Spans">
			{tree.map((node, i) => (
				<SpanRow key={`${node.span.id}-${node.span.path ?? i}`} node={node} depth={0} />
			))}
		</ul>
	);
}

function SpanRow({ node, depth }: { node: SpanNode; depth: number }) {
	const [open, setOpen] = useState(true);
	const { span } = node;
	const hasChildren = node.children.length > 0;
	return (
		<li>
			<div
				className="flex items-center gap-2 rounded px-2 py-1 hover:bg-zinc-800/50"
				style={{ paddingLeft: `${depth * 16 + 8}px` }}
			>
				{hasChildren ? (
					<button
						type="button"
						aria-expanded={open}
						aria-label={`${open ? "Close" : "Open"} ${node.label}`}
						onClick={() => setOpen((o) => !o)}
						className="w-4 text-zinc-500 hover:text-zinc-200"
					>
						{open ? "\u25BE" : "\u25B8"}
					</button>
				) : (
					<span className="w-4" aria-hidden="true" />
				)}
				<span className={cn("w-2 h-2 rounded-full shrink-0", span.ok ? "bg-green-500" : "bg-red-500")} aria-hidden="true" />
				<span className="font-mono text-zinc-200">{node.label}</span>
				<span className="font-mono text-zinc-500 truncate">{span.id}</span>
				{span.attempts && span.attempts > 1 ? <span className="text-amber-400">×{span.attempts}</span> : null}
				{span.error ? <span className="text-red-400 truncate">{span.error}</span> : null}
				<span className="ml-auto font-mono text-zinc-500">{formatDuration(span.ms)}</span>
			</div>
			{hasChildren && open && (
				<ul>
					{node.children.map((child, i) => (
						<SpanRow key={`${child.span.id}-${child.span.path ?? i}`} node={child} depth={depth + 1} />
					))}
				</ul>
			)}
		</li>
	);
}
