import { useQueries, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { queries } from "@/api/hooks";
import { type Series, type Span, observe, rangeOf } from "@/api/observe";
import { Empty, Lines, Panel, Rank, Skeleton, Stat } from "@/ds";
import { promDuration } from "@/lib/dashboard/timeRange";
import { count, duration } from "@/lib/format";
import { LOCALE, t } from "@/lib/lang";
import { split, stepName } from "@/lib/names";
import { ENDED } from "./measures";
import { Missing, Since } from "./parts";
import { change, filled, ranked } from "./series";

/** How far apart the points are, for each range, and how that is said. */
const EACH: Record<number, [seconds: number, said: string]> = {
	15: [60, t("por minuto")],
	60: [120, t("a cada 2 min")],
	360: [900, t("a cada 15 min")],
	1440: [3600, t("por hora")],
	10080: [21_600, t("a cada 6 h")],
	43200: [86_400, t("por dia")],
};

const PERCENT = new Intl.NumberFormat(LOCALE, { style: "percent", maximumFractionDigits: 1 });

const than = (minutes: number) => (minutes === 1440 ? t("ontem") : t("antes"));

export function Overview({ minutes }: { minutes: number }) {
	const [step, said] = EACH[minutes] ?? [3600, t("por hora")];
	const span: Span = { seconds: minutes * 60, step };
	const range = promDuration(span.seconds);
	const total = (filter: string, before = "") => `sum(increase(blok_workflow_runs_total{${filter}}[${range}]${before}))`;
	const half = (before = "") => `histogram_quantile(0.5, sum by (le) (increase(blok_workflow_duration_ms_bucket[${range}]${before})))`;
	const past = ` offset ${range}`;
	const [all, allPast, good, goodPast, median, medianPast, used, spent, many] = useQueries({
		queries: [
			total(ENDED),
			total(ENDED, past),
			total(`${ENDED},status="ok"`),
			total(`${ENDED},status="ok"`, past),
			half(),
			half(past),
			`sum by (workflow) (increase(blok_workflow_runs_total{${ENDED}}[${range}]))`,
			`sum by (workflow, step) (increase(blok_step_duration_ms_sum[${range}]))`,
			`sum by (workflow, step) (increase(blok_step_duration_ms_count[${range}]))`,
		].map((expr) => observe.value(expr)),
	});
	const chart = useQuery(observe.line(`sum(increase(blok_workflow_runs_total{${ENDED}}[${promDuration(step)}]))`, span));
	const stuck = useQuery(queries.count({ status: "stuck" })).data?.total;

	if (all?.isError && !all.data) return <Missing what="metrics" error={all.error} retry={all.refetch} />;
	if (!all || all.isPending || used?.isPending || chart.isPending) return <Loading />;

	const one = (query: { data?: Series[] } | undefined) => query?.data?.[0]?.points.at(-1)?.[1];
	/** Of the period before, only when the app has all of it. */
	const before = (query: { data?: Series[] } | undefined) => (query?.data?.[0]?.since ? undefined : one(query));
	const runs = Math.round(one(all) ?? 0);
	if (!runs && !before(allPast)) {
		return (
			<div className="page-mid">
				<Empty title={t("Nada para mostrar ainda")} />
			</div>
		);
	}

	const part = (good: number | undefined, of: number | undefined) => (of ? Math.min(1, (good ?? 0) / of) : undefined);
	const fine = part(one(good), one(all));
	const finePast = part(before(goodPast), before(allPast));
	const time = one(median);
	const timePast = before(medianPast);
	const more = change(runs, before(allPast));
	const since = all.data?.[0]?.since;
	const { end, start } = rangeOf(span);
	const points = filled(chart.data?.[0]?.points ?? [], span, end).map(([at, value]): [number, number] => [at, Math.round(value)]);
	const calls = new Map(many?.data?.map((row) => [`${row.labels.workflow} ${row.labels.step}`, row.points.at(-1)?.[1] ?? 0]));
	const slow = ranked(spent?.data ?? [])
		.map((row) => ({ ...row, value: row.value / (calls.get(`${row.labels.workflow} ${row.labels.step}`) || Number.POSITIVE_INFINITY) }))
		.filter((row) => row.value > 0)
		.sort((a, b) => b.value - a.value);

	return (
		<>
			<div className="stats">
				<section className="gp">
					<Stat name={t("Execuções")} value={count(runs)} note={more && (more === t("igual") ? t("igual a {value}", { value: than(minutes) }) : t("{more} que {value}", { more, value: than(minutes) }))} />
				</section>
				<section className="gp">
					<Stat name={t("Deram certo")} value={fine === undefined ? t("sem valor") : PERCENT.format(fine)} note={finePast !== undefined && `${PERCENT.format(finePast)} ${than(minutes)}`} />
				</section>
				<section className="gp">
					<Stat name={t("Metade em até")} value={time ? duration(time) : t("sem valor")} note={!!timePast && `${duration(timePast)} ${than(minutes)}`} />
				</section>
				<section className="gp">
					<Stat name={t("Presas")} value={stuck === undefined ? "…" : count(stuck)} color={stuck ? "var(--rtxt)" : undefined} note={!!stuck && <Link to="/runs" search={{ tab: "failed" }} className="crumb">{t("Ver")}</Link>} />
				</section>
			</div>
			<Panel title={t("Execuções {said}", { said })} right={since && <Since at={since} />}>
				<Lines label={t("Execuções {said}", { said })} lines={[{ name: t("Execuções"), color: "var(--green)", points }]} start={start} end={end} step={step} format={(value) => count(value)} />
			</Panel>
			<div className="halves">
				<Panel title={t("Mais usados")}>
					<Rank
						rows={ranked(used?.data ?? [])
							.slice(0, 6)
							.map(({ labels: { workflow = "" }, value }) => ({
								key: workflow,
								title: workflow,
								name: (
									<Link to="/w/$" params={{ _splat: workflow }} className="crumb">
										{split(workflow).name}
									</Link>
								),
								value,
								text: count(Math.max(1, Math.round(value))),
							}))}
					/>
				</Panel>
				<Panel title={t("Mais lentos")}>
					<Rank
						rows={slow.slice(0, 6).map(({ labels: { workflow = "", step = "" }, value }) => ({
							key: `${workflow} ${step}`,
							title: t("{name}, em {name2}", { name: stepName(step), name2: split(workflow).name }),
							name: (
								<Link to="/w/$" params={{ _splat: workflow }} className="crumb">
									{stepName(step)}
								</Link>
							),
							value,
							text: duration(value),
						}))}
					/>
				</Panel>
			</div>
		</>
	);
}

function Loading() {
	return (
		<div aria-busy="true" style={{ display: "contents" }}>
			<div className="stats">
				{[90, 80, 100, 60].map((width) => (
					<section key={width} className="gp" style={{ height: 120, boxSizing: "border-box" }}>
						<Skeleton width={width} />
						<div style={{ height: 22 }} />
						<Skeleton width={width + 20} height={24} />
					</section>
				))}
			</div>
			<Panel title={<Skeleton width={140} />}>
				<div style={{ height: 290 }} />
			</Panel>
		</div>
	);
}
