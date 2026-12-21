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
