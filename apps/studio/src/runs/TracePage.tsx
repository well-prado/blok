import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect } from "react";
import { app } from "@/api/client";
import { queries, useAbout } from "@/api/hooks";
import { Button, Empty, Mark, type Span, type Tone, Skeleton, Trace } from "@/ds";
import { duration } from "@/lib/format";
import { t } from "@/lib/lang";
import { split, stepName } from "@/lib/names";
import { Header, Page, Trouble } from "@/shell/Page";
import { runName } from "./Actions";

export interface TraceSpan {
	spanId: string;
	parentSpanId?: string;
	name: string;
	kind: "run" | "step" | "external";
	service?: string;
	runId?: string;
	startMs: number;
	durationMs: number;
	ok: boolean;
}

export interface Spans {
	/** The app's own spans as it kept them: a step read again from the journal has no attempts. */
	spans: { recordedAtMs: number; runId: string; span: { path?: string; key?: string; ms: number; attempts?: number } }[];
	trace: { traceId: string; spans: TraceSpan[] } | null;
}

const COLORS: Tone[] = ["data", "amber", "t1", "port"];

/** The trace as rows, each under what called it, and the services by their colour. */
export function drawTrace(answer: Spans, app: string): { rows: Span[]; services: { name: string; color: Tone }[] } {
	const replayed = new Set(answer.spans.filter(({ span }) => span.attempts === 0).map((one) => `${one.runId} ${one.span.path ?? one.span.key} ${one.span.ms}`));
	const spans = (answer.trace?.spans ?? []).filter((span) => !(span.kind === "step" && replayed.has(`${span.runId} ${span.name} ${span.durationMs}`)));
	const ids = new Set(spans.map((span) => span.spanId));
	const under = new Map<string | undefined, TraceSpan[]>();
	for (const span of spans) {
		const parent = span.parentSpanId && ids.has(span.parentSpanId) && span.parentSpanId !== span.spanId ? span.parentSpanId : undefined;
		under.set(parent, [...(under.get(parent) ?? []), span]);
	}
	const endOf = (span: TraceSpan): number => Math.max(span.startMs + span.durationMs, ...(under.get(span.spanId) ?? []).map(endOf));
	const from = Math.min(...spans.map((span) => span.startMs));
	const whole = Math.max(...spans.map((span) => span.startMs + span.durationMs)) - from || 1;
	const services = [app, ...new Set(spans.flatMap((span) => span.service ?? []))].map((name, index) => ({
		name,
		color: index ? (COLORS[(index - 1) % COLORS.length] as Tone) : ("green" as Tone),
	}));
	const rows: Span[] = [];
	const add = (parent: string | undefined, depth: number) => {
		for (const span of (under.get(parent) ?? []).toSorted((a, b) => a.startMs - b.startMs)) {
			// A run that waited is as long as from its first step to its last.
			const ms = span.kind === "run" ? endOf(span) - span.startMs : span.durationMs;
			rows.push({
				id: span.spanId,
				name: span.kind === "run" ? split(span.name).name : span.kind === "step" ? stepName(span.name) : span.name,
				service: span.service ?? (depth ? "" : app),
				depth,
				color: span.ok ? (services.find((one) => one.name === (span.service ?? app))?.color ?? "green") : "red",
				start: ((span.startMs - from) / whole) * 100,
				width: (ms / whole) * 100,
				time: duration(ms),
			});
			add(span.spanId, depth + 1);
		}
	};
	add(undefined, 0);
	return { rows, services };
}

export function TracePage({ id }: { id: string }) {
	const go = useNavigate();
	const run = useQuery(queries.run(id));
	const spans = useQuery({ queryKey: ["spans", id], queryFn: () => app<Spans>(`/runs/${encodeURIComponent(id)}/spans`) });
	const name = useAbout().data?.app ?? "app";
	const drawn = spans.data && drawTrace(spans.data, name);
	const workflow = run.data?.run.workflow;
	return (
		<Page label={t("Rastro")}>
			<Header path={[t("Execuções")]} title={run.data ? runName(run.data.run) : ""} />
			{run.isError || spans.isError ? (
				<Trouble error={run.error ?? spans.error} retry={() => Promise.all([run.refetch(), spans.refetch()])} />
			) : (
				<div className="page-body scr">
					<div className="bar" style={{ gap: 20, minHeight: 36 }}>
						{drawn?.services.map((service) => (
							<span key={service.name} className="bar" style={{ fontSize: 14 }}>
								<Mark color={service.color} />
								{service.name}
							</span>
						))}
						<span style={{ flex: 1 }} />
						{workflow && (
							<Button variant="secondary" icon="flow" onClick={() => go({ to: "/w/$", params: { _splat: workflow }, search: { view: "runs", run: id } })}>
								{t("Ver no canvas")}
							</Button>
						)}
					</div>
					{drawn && !drawn.rows.length ? (
						<div className="page-mid">
							<Empty shape="hbb" title={t("Sem rastro desta execução")} />
						</div>
					) : (
						<section className="gp runs-list trace-list" aria-busy={!drawn}>
							{drawn ? (
								<Trace spans={drawn.rows} />
							) : (
								<div style={{ padding: 20, display: "flex", flexDirection: "column", gap: 26 }}>
									{[900, 160, 240, 90].map((width) => (
										<Skeleton key={width} width={width} height={14} />
									))}
								</div>
							)}
						</section>
					)}
				</div>
			)}
		</Page>
	);
}

/** An address with only a run's id: its workflow is found, then its canvas opens. */
export function RunDoor({ id }: { id: string }) {
	const go = useNavigate();
	const run = useQuery(queries.run(id));
	const workflow = run.data?.run.workflow;
	useEffect(() => {
		if (workflow) go({ to: "/w/$", params: { _splat: workflow }, search: { view: "runs", run: id }, replace: true });
	}, [workflow, go, id]);
	return (
		<Page label={t("Execução")}>
			<Header path={[t("Execuções")]} title="" />
			{run.isError && <Trouble error={run.error} retry={run.refetch} />}
		</Page>
	);
}
