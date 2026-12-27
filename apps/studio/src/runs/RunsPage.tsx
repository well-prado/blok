import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useRef, useState } from "react";
import { type ApiError, v1 } from "@/api/client";
import { queries, useCan, useRunList } from "@/api/hooks";
import { useKnown } from "@/api/known";
import type { RunRow, ScheduleRuns } from "@/api/types";
import { LOOK, WORD, drawRun, isOpen } from "@/canvas/silhouette";
import { Button, Chip, type Column, Empty, Icon, Mono, type Place, Popover, Search, Select, Silhouette, Skeleton, Status, Table, Tabs, Tick, below, cx, silhouetteWidth } from "@/ds";
import { useNow } from "@/lib/clock";
import { ago, count, duration, moment } from "@/lib/format";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { Header, Page, Trouble } from "@/shell/Page";
import { usePhone } from "@/shell/phone";
import { useSay } from "@/shell/Toasts";
import { PERIODS, type RunsSearch, STARTERS, TIMES, type Tab, chips, starterOf, timesOf, toCsv, toQuery, together } from "./filters";

const COLUMNS: Column[] = [
	{ name: t("Estado"), width: "150px" },
	{ name: "Workflow", width: "minmax(140px, 1.1fr)" },
	{ name: t("Caminho"), width: "minmax(250px, 1.2fr)" },
	{ name: t("Quem começou"), width: "minmax(210px, 1.1fr)" },
	{ name: t("Durou"), width: "100px", align: "right" },
	{ name: t("Quando"), width: "70px", align: "right" },
	{ name: t("Nº"), width: "60px", align: "right" },
];

const TABS: { value: Tab | "all"; text: string }[] = [
	{ value: "all", text: t("Todas") },
	{ value: "open", text: t("Rodando") },
	{ value: "failed", text: t("Falharam") },
	{ value: "undone", text: t("Desfeitas") },
];

/** The API runs up to this many again at once. */
const MOST = 100;

export function RunsPage({ search }: { search: RunsSearch }) {
	const go = useNavigate();
	const change = (next: Partial<RunsSearch>) => go({ to: "/runs", search: { ...search, ...next }, replace: true });
	const active = chips(search);
	const filtered = active.length > 0 || !!search.q || !!search.tab;
	// A schedule of every second would be the whole list: what each one ran is a row.
	const list = useRunList({ ...toQuery(search), ...(filtered ? {} : { startedBy: "!cron" }) });
	const schedules = useQuery({ ...queries.scheduleRuns(new Date().setHours(0, 0, 0, 0)), enabled: !filtered }).data;
	const runs = useMemo(() => list.data?.pages.flatMap((page) => page.runs) ?? [], [list.data]);
	const all = useMemo(() => together(runs, (!filtered && schedules) || [], list.hasNextPage), [runs, filtered, schedules, list.hasNextPage]);
	const known = useKnown(useMemo(() => all.map((one) => ("run" in one ? one.run : one).workflow), [all]));
	const now = useNow(runs.some((run) => isOpen(run.status)) ? 1000 : 10_000);
	const [filters, setFilters] = useState<Place | null>(null);
	const [picked, setPicked] = useState<string[]>([]);
	const can = useCan();
	const phone = usePhone();

	const pick = (id: string, on: boolean) => setPicked(on ? [...picked, id] : picked.filter((one) => one !== id));
	const rows = all.map((one) => {
		const joined = "run" in one ? one : null;
		const run = "run" in one ? one.run : one;
		const workflow = known.get(run.workflow);
		const { shape, fills } = drawRun(workflow?.info, workflow?.entries, run.status, run.path ?? []);
		const time = run.durationMs ?? Math.max(0, now - run.startedAtMs);
		const on = picked.includes(run.id);
		return {
			key: joined ? run.workflow : run.id,
			selected: on,
			link: linkOf(one),
			cells: [
				<span key="state" className={cx(!joined && "run-state", picked.length > 0 && "picking")} title={run.error ?? undefined}>
					{!joined && <Tick checked={on} onChange={(next) => pick(run.id, next)} label={t("Escolher nº {number}", { number: run.number })} />}
					<Status look={LOOK[run.status]}>{WORD[run.status]}</Status>
				</span>,
				<b key="name" title={run.workflow}>
					{split(run.workflow).name}
				</b>,
				<Silhouette key="path" shape={shape} fills={fills} label={t("Caminho da nº {number}", { number: run.number })} />,
				<span key="by" style={{ color: joined?.failed ? "var(--rtxt)" : "var(--t2)" }}>
					{joined ? timesOf(joined) : starterOf(run, workflow?.info)}
				</span>,
				<Mono key="time">{run.status === "retrying" && run.attempt ? t("{attempt}ª vez", { attempt: run.attempt }) : duration(time)}</Mono>,
				<span key="when" title={moment(run.startedAtMs)}>
					<Mono color="t3">{ago(run.startedAtMs, now)}</Mono>
				</span>,
				joined ? (
					<span key="number" title={t("Várias execuções")} style={{ display: "inline-flex", verticalAlign: "middle", color: "var(--t3)" }}>
						<Icon name="loop" size={15} />
					</span>
				) : (
					<Mono key="number" color="t3">
						{run.number}
					</Mono>
				),
			],
		};
	});

	return (
		<Page label={t("Execuções")}>
			<Header title={t("Execuções")} />
			<div className="page-body scr">
				<div className="bar">
					<Tabs label={t("Estado")} items={TABS} value={search.tab ?? "all"} onChange={(tab) => change({ tab: tab === "all" ? undefined : tab })} />
					{active.map((chip) => (
						<Chip key={chip.key} onRemove={() => change({ [chip.key]: undefined })}>
							{chip.text}
						</Chip>
					))}
					{!phone && <span style={{ flex: 1 }} />}
					<Find value={search.q ?? ""} onChange={(q) => change({ q: q || undefined })} />
					<Button variant="secondary" icon="filter" selected={!!filters} onClick={(event) => setFilters(filters ? null : below(event.currentTarget, 302, "right"))}>
						{t("Filtros")}
					</Button>
				</div>
				{list.isError && !all.length ? (
					<Trouble error={list.error} retry={list.refetch} />
				) : list.isPending ? (
					<Loading />
				) : all.length ? (
					<>
						{phone ? (
							<div className="run-cards" style={{ opacity: list.isPlaceholderData ? 0.6 : 1 }}>
								{all.map((one) => {
									const run = "run" in one ? one.run : one;
									const workflow = known.get(run.workflow);
									const { shape, fills } = drawRun(workflow?.info, workflow?.entries, run.status, run.path ?? []);
									return (
										<Link key={"run" in one ? run.workflow : run.id} {...linkOf(one)} className="gp hit run-card">
											<span>
												<Status look={LOOK[run.status]}>{WORD[run.status]}</Status>
												<Mono color="t3">{ago(run.startedAtMs, now)}</Mono>
											</span>
											<span>
												<b className="cut">{split(run.workflow).name}</b>
												{"run" in one && <Mono color="t3">{`${count(one.times)}×`}</Mono>}
												<Silhouette shape={shape} fills={fills} scale={Math.min(0.62, 190 / silhouetteWidth(shape))} label={t("Caminho da nº {number}", { number: run.number })} />
											</span>
										</Link>
									);
								})}
							</div>
						) : (
							<section className="gp runs-list" style={{ opacity: list.isPlaceholderData ? 0.6 : 1 }}>
								<Table label={t("Execuções")} columns={COLUMNS} rows={rows} minWidth={1060} />
							</section>
						)}
						{list.hasNextPage && <More busy={list.isFetchingNextPage} onMore={list.fetchNextPage} />}
					</>
				) : (
					<div className="page-mid">
						{filtered ? (
							<Empty
								shape="hbdb"
								title={t("Nenhuma execução com esses filtros")}
								action={
									<Button variant="secondary" onClick={() => go({ to: "/runs", search: {} })}>
										{t("Limpar filtros")}
									</Button>
								}
							/>
						) : (
							<Empty shape="hbbb" title={t("Nada rodou ainda")} />
						)}
					</div>
				)}
			</div>
			{filters && <Filters at={filters} search={search} onClose={() => setFilters(null)} onApply={(next) => change(next)} />}
			{picked.length > 0 && <Picked runs={runs.filter((run) => picked.includes(run.id))} rerun={can.operate} onDone={() => setPicked([])} />}
		</Page>
	);
}

/** A run opens on the canvas; what a schedule ran opens as a list. */
const linkOf = (one: RunRow | ScheduleRuns) =>
	"run" in one
		? ({ to: "/runs", params: {}, search: { workflow: one.run.workflow, by: "cron" } } as const)
		: ({ to: "/w/$", params: { _splat: one.workflow }, search: { view: "runs", run: one.id } } as const);

/** The search waits for the typing to stop. */
function Find({ value, onChange }: { value: string; onChange: (value: string) => void }) {
	const [text, setText] = useState(value);
	const tell = useRef(onChange);
	tell.current = onChange;
	useEffect(() => setText(value), [value]);
	useEffect(() => {
		if (text.trim() === value) return;
		const due = setTimeout(() => tell.current(text.trim()), 300);
		return () => clearTimeout(due);
	}, [text, value]);
	const phone = usePhone();
	return <Search width={phone ? "calc(100% - 98px)" : undefined} value={text} onChange={setText} placeholder={t("Nº, etiqueta ou id")} />;
}

function Filters({ at, search, onClose, onApply }: { at: Place; search: RunsSearch; onClose: () => void; onApply: (next: Partial<RunsSearch>) => void }) {
	const workflows = useQuery(queries.workflows()).data ?? [];
	const [draft, setDraft] = useState(search);
	const apply = (next: Partial<RunsSearch>) => {
		onApply(next);
		onClose();
	};
	return (
		<Popover label={t("Filtros")} role="dialog" at={at} width={302} onClose={onClose}>
			<div className="filters">
				<Select
					label="Workflow"
					value={draft.workflow ?? ""}
					options={[{ value: "", text: t("Qualquer um|workflow") }, ...workflows.map((one) => ({ value: one.id, text: [...split(one.id).folders, split(one.id).name].join("/") }))]}
					onChange={(value) => setDraft({ ...draft, workflow: value || undefined })}
				/>
				<Select label={t("Período")} value={String(draft.last ?? "")} options={[{ value: "", text: t("Qualquer dia") }, ...PERIODS]} onChange={(value) => setDraft({ ...draft, last: Number(value) || undefined })} />
				<Select label={t("Durou mais que")} value={String(draft.min ?? "")} options={[{ value: "", text: t("Qualquer tempo") }, ...TIMES]} onChange={(value) => setDraft({ ...draft, min: Number(value) || undefined })} />
				<Select label={t("Começou por")} value={draft.by ?? ""} options={[{ value: "", text: t("Qualquer um") }, ...STARTERS]} onChange={(value) => setDraft({ ...draft, by: value || undefined })} />
				<div style={{ display: "flex", justifyContent: "flex-end", gap: 8 }}>
					<Button onClick={() => apply({ workflow: undefined, last: undefined, min: undefined, by: undefined })}>{t("Limpar")}</Button>
					<Button variant="primary" onClick={() => apply({ workflow: draft.workflow, last: draft.last, min: draft.min, by: draft.by })}>
						{t("Aplicar")}
					</Button>
				</div>
			</div>
		</Popover>
	);
}

interface Batch {
	started: unknown[];
	skipped: unknown[];
}

const plural = (many: number, one: string, more: string) => `${count(many)} ${many === 1 ? one : more}`;

function Picked({ runs, rerun, onDone }: { runs: RunRow[]; rerun: boolean; onDone: () => void }) {
	const cache = useQueryClient();
	const say = useSay();
	const go = useNavigate();
	// A run that was not journaled left no request to run again.
	const ended = runs.filter((run) => run.durable && !isOpen(run.status) && run.status !== "stuck");
	const [key] = useState(() => `studio:${crypto.randomUUID()}`);
	const again = useMutation<Batch, ApiError>({
		mutationFn: () => v1("/runs/rerun", { method: "POST", body: { runs: ended.map((run) => run.id) }, headers: { "idempotency-key": key } }),
		onSuccess: ({ started, skipped }) => {
			const left = skipped.length ? t(", {count}", { count: plural(skipped.length, t("ficou de fora"), t("ficaram de fora")) }) : "";
			say({ text: plural(started.length, t("rodando de novo"), t("rodando de novo")) + left, color: skipped.length ? "amber" : "green" });
			cache.invalidateQueries({ queryKey: ["runs"] });
			onDone();
		},
		onError: (error) => say({ text: error.message, color: "red" }),
	});
	const save = () => {
		const link = document.createElement("a");
		link.href = URL.createObjectURL(new Blob([toCsv(runs)], { type: "text/csv;charset=utf-8" }));
		link.download = "execucoes.csv";
		link.click();
		setTimeout(() => URL.revokeObjectURL(link.href), 1000);
	};
	const [a, b] = runs;
	return (
		<div className="toast-at" style={{ bottom: 24 }}>
			<div role="toolbar" aria-label={t("Execuções escolhidas")} className="pan dock">
				<span style={{ padding: "0 10px", fontSize: 14 }}>{plural(runs.length, t("escolhida"), t("escolhidas"))}</span>
				{rerun && (
					<Button variant="secondary" icon="refresh" disabled={!ended.length || ended.length > MOST || again.isPending} onClick={() => again.mutate()}>
						{t("Rodar de novo")}
					</Button>
				)}
				{runs.length === 2 && a && b && (
					<Button icon="copy" onClick={() => go({ to: "/runs/compare", search: { a: b.id, b: a.id } })}>
						{t("Comparar")}
					</Button>
				)}
				<Button onClick={save}>{t("Exportar")}</Button>
				<Button icon="x" label={t("Soltar")} onClick={onDone} />
			</div>
		</div>
	);
}

/** Reads the next page when the end of the list comes near. */
function More({ busy, onMore }: { busy: boolean; onMore: () => void }) {
	const foot = useRef<HTMLDivElement>(null);
	const read = useRef(onMore);
	read.current = onMore;
	useEffect(() => {
		if (!foot.current || busy) return;
		const watch = new IntersectionObserver(([seen]) => seen?.isIntersecting && read.current(), { rootMargin: "400px" });
		watch.observe(foot.current);
		return () => watch.disconnect();
	}, [busy]);
	return (
		<div ref={foot} style={{ display: "grid", justifyItems: "center", padding: "4px 0 12px" }}>
			<Button disabled={busy} onClick={onMore}>
				{busy ? t("Lendo") : t("Mais")}
			</Button>
		</div>
	);
}

function Loading() {
	const rows = [240, 190, 250, 90, 250, 170, 120, 210].map((width, index) => ({
		key: String(index),
		cells: [70, 100, width, 80, 50, 40, 30].map((wide, cell) => (
			<span key={COLUMNS[cell]?.width} style={{ display: "flex", justifyContent: cell > 3 ? "flex-end" : "flex-start" }}>
				<Skeleton width={wide} height={cell === 2 ? 20 : 10} />
			</span>
		)),
	}));
	return (
		<section className="gp runs-list" aria-busy="true">
			<Table label={t("Execuções")} columns={COLUMNS} rows={rows} minWidth={1060} />
		</section>
	);
}
