/**
 * A run's spans as a tree (ADR 0035): the parent of a span is the span whose `path` equals its
 * `within`, so a sub-workflow called twice shows two subtrees, each under its own call. A span
 * with no `within`, an old one with neither `path` nor `within`, or one whose parent is missing
 * stays at the top. Order follows the spans as recorded.
 */

export interface RunSpan {
	id: string;
	kind?: string;
	parent?: string;
	key?: string;
	ms: number;
	attempts?: number;
	ok: boolean;
	error?: string;
	path?: string;
	within?: string;
}

/** One row of `/__blok/api/runs/:id/spans`. */
export interface TraceSpanRow {
	runId?: string;
	span: RunSpan;
	recordedAtMs?: number;
}

export interface SpanNode {
	span: RunSpan;
	/** What the row shows: the last part of its path (`fan[1]`), else the node or workflow id. */
	label: string;
	children: SpanNode[];
}

export function spanLabel(span: RunSpan): string {
	if (span.path) {
		const parts = span.path.split(":");
		return parts[parts.length - 1] || span.path;
	}
	return span.id;
}

export function buildSpanTree(spans: RunSpan[]): SpanNode[] {
	const nodes = spans.map((span) => ({ span, label: spanLabel(span), children: [] as SpanNode[] }));
	const byPath = new Map<string, SpanNode>();
	for (const node of nodes) {
		// The first span at a path owns it: a retried call records the same path again.
		if (node.span.path && !byPath.has(node.span.path)) byPath.set(node.span.path, node);
	}
	const roots: SpanNode[] = [];
	for (const node of nodes) {
		const parent = node.span.within ? byPath.get(node.span.within) : undefined;
		if (parent && parent !== node) parent.children.push(node);
		else roots.push(node);
	}
	return roots;
}

/** How many spans a tree holds, its subtrees included. */
export function countSpans(nodes: SpanNode[]): number {
	return nodes.reduce((n, node) => n + 1 + countSpans(node.children), 0);
}

/**
 * One span of a run's whole trace (CLOUD-15), from `trace.spans` of `/__blok/api/runs/:id/spans`:
 * BLOK runs (`kind: "run"`), their steps, and spans outside services sent over OTLP
 * (`external: true`), all named by their W3C span ids.
 */
export interface TraceViewSpan {
	spanId: string;
	parentSpanId?: string;
	name: string;
	kind: "run" | "step" | "external";
	external: boolean;
	service?: string;
	runId?: string;
	startMs: number;
	durationMs: number;
	ok: boolean;
	error?: string;
	attributes?: Record<string, unknown>;
}

export interface TraceView {
	traceId: string;
	spans: TraceViewSpan[];
}

export interface TraceNode {
	span: TraceViewSpan;
	children: TraceNode[];
}

/**
 * The trace as one tree: each span goes under the span named by its `parentSpanId`, whoever made
 * it, so an outside service's span sits under the BLOK step or run that called it and a BLOK run it
 * called sits under it. A span whose parent is not here (the trace's root, or a parent this host
 * never saw) is a root. Siblings are in start order; a cycle in bad data cannot hide a span.
 */
export function buildTraceTree(spans: TraceViewSpan[]): TraceNode[] {
	const nodes = new Map<string, TraceNode>();
	for (const span of spans) {
		// The first copy of a span id wins, as the stores keep it.
		if (!nodes.has(span.spanId)) nodes.set(span.spanId, { span, children: [] });
	}
	const roots: TraceNode[] = [];
	for (const node of nodes.values()) {
		const parentId = node.span.parentSpanId;
		const parent = parentId ? nodes.get(parentId) : undefined;
		if (parent && parent !== node && !isAncestor(node, parent, nodes)) parent.children.push(node);
		else roots.push(node);
	}
	const byStart = (a: TraceNode, b: TraceNode) => a.span.startMs - b.span.startMs;
	const sort = (list: TraceNode[]) => {
		list.sort(byStart);
		for (const n of list) sort(n.children);
	};
	sort(roots);
	return roots;
}

/** Whether `node` is already above `parent` (bad data with a cycle). */
function isAncestor(node: TraceNode, parent: TraceNode, nodes: Map<string, TraceNode>): boolean {
	const seen = new Set<string>();
	let at: TraceNode | undefined = parent;
	while (at?.span.parentSpanId && !seen.has(at.span.spanId)) {
		seen.add(at.span.spanId);
		if (at.span.parentSpanId === node.span.spanId) return true;
		at = nodes.get(at.span.parentSpanId);
	}
	return false;
}

/** Whether a trace reaches past one run: an outside service's span or another BLOK run. */
export function traceLeavesRun(trace: TraceView | null | undefined): boolean {
	if (!trace) return false;
	const runs = new Set(trace.spans.filter((s) => s.kind === "run").map((s) => s.runId));
	return runs.size > 1 || trace.spans.some((s) => s.external);
}

/** How many spans a trace tree holds. */
export function countTraceSpans(nodes: TraceNode[]): number {
	return nodes.reduce((n, node) => n + 1 + countTraceSpans(node.children), 0);
}
