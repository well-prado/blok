import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { queries } from "@/api/hooks";
import { useKnown } from "@/api/known";
import type { ComparedStep, Run, RunDetail } from "@/api/types";
import { LOOK, WORD, drawRun } from "@/canvas/silhouette";
import { lineOf } from "@/canvas/preview";
import { Mono, Silhouette, Skeleton, Status, Table } from "@/ds";
import { duration } from "@/lib/format";
import { t } from "@/lib/lang";
import { stepName } from "@/lib/names";
import { Header, Page, Trouble } from "@/shell/Page";
import { runName } from "./Actions";

/** The steps worth a row: of either run, without what neither did. */
export function rowsOf(steps: ComparedStep[]) {
	const ran = (side: ComparedStep["a"]) => !!side && side.state !== "not_run";
	return steps
		.filter((step) => !step.path.startsWith("undo:") && (ran(step.a) || ran(step.b)))
		.map((step) => ({ ...step, parts: step.a?.state !== step.b?.state || (step.a?.error ?? null) !== (step.b?.error ?? null) }));
}

export function ComparePage({ a, b }: { a: string; b: string }) {
	const compared = useQuery(queries.compare(a, b));
	return (
		<Page label={t("Comparar execuções")}>
			<Header path={[t("Execuções")]} title={t("comparar")} />
			{compared.isError ? (
				<Trouble error={compared.error} retry={compared.refetch} />
			) : (
				<div className="page-body scr">
					<div className="two">
						<Side id={a} run={compared.data?.a} side="a" steps={compared.data && rowsOf(compared.data.steps)} />
						<Side id={b} run={compared.data?.b} side="b" steps={compared.data && rowsOf(compared.data.steps)} />
					</div>
				</div>
			)}
		</Page>
	);
}

const COLUMNS = [
	{ name: t("Bloco"), width: "minmax(0, 1fr)" },
	{ name: t("Saiu"), width: "minmax(0, 1.5fr)" },
	{ name: t("Durou"), width: "90px", align: "right" as const },
];

function Side({ id, run, side, steps }: { id: string; run?: Run; side: "a" | "b"; steps?: ReturnType<typeof rowsOf> }) {
	const detail = useQuery(queries.run(id)).data;
	const known = useKnown(run ? [run.workflow] : []).get(run?.workflow ?? "");
	if (!run || !steps) {
		return (
			<section className="gp side" aria-busy="true" style={{ padding: 20, display: "flex", flexDirection: "column", gap: 28 }}>
				{[90, 280, 200, 240, 180].map((width) => (
					<Skeleton key={width} width={width} height={width === 280 ? 28 : 10} />
				))}
			</section>
		);
	}
	const path = steps.flatMap((step) => (step[side] ? [{ path: step.path, state: step[side].state }] : []));
	const { shape, fills } = drawRun(known?.info, known?.entries, run.status, path);
	return (
		<section className="gp side" aria-label={runName(run)}>
			<div className="panel-top">
				<h2>
					<Link to="/w/$" params={{ _splat: run.workflow }} search={{ view: "runs", run: run.id }}>
						{runName(run)}
					</Link>
				</h2>
				<Status look={LOOK[run.status]}>{WORD[run.status]}</Status>
			</div>
			<div style={{ padding: "12px 20px 28px" }}>
				<Silhouette shape={shape} fills={fills} scale={1.2} />
			</div>
			<Table
				label={t("Blocos da {name}", { name: runName(run) })}
				columns={COLUMNS}
				rows={steps.map((step) => ({
					key: step.path,
					selected: step.parts,
					cells: [
						stepName(step.path),
						<Mono key="out" color={step[side]?.error ? "rtxt" : step.parts ? "t1" : "t2"}>
							{outOf(step.path, step[side], detail)}
						</Mono>,
						<Mono key="time" color={step.parts ? "t1" : "t3"}>
							{step[side]?.durationMs != null && duration(step[side].durationMs)}
						</Mono>,
					],
				}))}
			/>
		</section>
	);
}

function outOf(path: string, side: ComparedStep["a"], detail: RunDetail | undefined): string {
	if (!side || side.state === "not_run") return t("não rodou");
	if (side.error) return side.error;
	const steps = detail?.steps.filter((step) => step.path === path) ?? [];
	if (steps[0]?.event) return steps[0].event;
	return lineOf(steps.length ? { steps } : undefined);
}
