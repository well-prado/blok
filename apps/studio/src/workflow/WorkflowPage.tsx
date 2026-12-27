import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { type ReactNode, useCallback, useMemo, useRef, useState } from "react";
import { useLiveRun, useLiveWorkflow } from "@/api/live";
import { queries, useCan } from "@/api/hooks";
import type { RunDetail, RunRow, WorkflowDetail } from "@/api/types";
import { BlockList } from "@/canvas/BlockList";
import { Canvas, type CanvasHandle, type Insets } from "@/canvas/Canvas";
import { entriesOf, infoOf } from "@/canvas/entries";
import { type Block, buildGraph } from "@/canvas/graph";
import { layout } from "@/canvas/layout";
import { playOf } from "@/canvas/play";
import { LOOK, WORD, isOpen } from "@/canvas/silhouette";
import type { Fact, Opened } from "@/canvas/sizes";
import { EditPage } from "@/edit/EditPage";
import { fileOf } from "@/edit/api";
import { Button, Empty, Mark, Mono, Status, Tabs, Toast, cx, tone } from "@/ds";
import { useNow } from "@/lib/clock";
import { ago, brief, duration, moment, title } from "@/lib/format";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { RunActions, runName } from "@/runs/Actions";
import { useNotices } from "@/notices/api";
import { Timeline } from "@/runs/Timeline";
import { useFilm } from "@/runs/useFilm";
import { Header, Page, Trouble } from "@/shell/Page";
import { usePhone } from "@/shell/phone";
import { TestsView } from "@/tests/TestsView";
import { CODE_WIDTH, CodePanel } from "./CodePanel";

export interface WorkflowSearch {
	view?: "runs" | "tests";
	run?: string;
	block?: string;
	code?: boolean;
	/** Opened to run it. */
	try?: boolean;
	/** A test to run on the canvas. */
	case?: string;
}

/** As many of its last runs as the strip shows. */
const STRIP = 28;
const NO_RUNS: RunRow[] = [];

export function WorkflowPage({ id, search }: { id: string; search: WorkflowSearch }) {
	const detail = useQuery(queries.workflow(id));
	const recent = useQuery(queries.runs({ workflow: id, limit: STRIP }, 10_000));
	const runs = recent.data?.runs ?? NO_RUNS;
	// One nobody saved yet has no news to follow.
	useLiveWorkflow(detail.data ? id : undefined);
	const watching = search.view === "runs";
	const runId = watching ? (search.run ?? runs[0]?.id) : runs.find((run) => !isOpen(run.status))?.id;
	const run = useQuery({ ...queries.run(runId ?? ""), enabled: !!runId, placeholderData: undefined });
	const go = useNavigate();
	const { folders, name } = split(id);
	const can = useCan();
	const phone = usePhone();

	const change = useCallback(
		(next: Partial<WorkflowSearch>, replace = false) => go({ to: "/w/$", params: { _splat: id }, search: (old: WorkflowSearch) => ({ ...old, ...next }), replace }),
		[go, id],
	);
	// A workflow that is not loaded may be a draft nobody saved, or a file with an error.
	// Asking for it again is no reason to take the page away from who is editing.
	const missing = !detail.data && detail.errorUpdateCount > 0;
	const editable = can.edit && (detail.data ? detail.data.workflow.language === "json" : missing);
	// A file that did not load, in a language nobody edits here.
	const trouble = useNotices().data?.notices.find((one) => one.kind === "not_reloaded" && !!one.to.file && one.to.file === detail.data?.workflow.file);
	const tabs = (
		<Tabs
			label={t("Partes do workflow")}
			items={[
				{ value: "canvas", text: phone ? t("Blocos") : can.edit ? t("Editar") : "Canvas" },
				{ value: "runs", text: t("Execuções") },
				...(can.test ? [{ value: "tests", text: t("Testes") }] : []),
			]}
			value={search.view ?? "canvas"}
			onChange={(view) => change({ view: view === "runs" || view === "tests" ? view : undefined, run: undefined, block: undefined, case: undefined })}
		/>
	);
	const header = (
		<Header
			path={folders.map(title)}
			title={name}
			middle={tabs}
			right={detail.data?.workflow.file && detail.data.workflow.language !== "json" && <Mono color="t3">{detail.data.workflow.file.split("/").pop()}</Mono>}
		/>
	);

	// A run of a workflow that is not there any more still knows the version it ran.
	const gone = detail.isError && watching && run.data?.workflow ? run.data.workflow : null;
	if ((detail.isPending && !missing) || (watching && recent.isPending)) return <Page label={name}>{header}</Page>;
	if (search.view === "tests" && can.test) {
		const http = detail.data?.definition.trigger?.http as { auth?: { mode?: string } } | undefined;
		return (
			<Page label={name}>
				{header}
				<TestsView id={id} definition={detail.data?.definition} last={run.data ?? null} hasRoute={!!http} signsIn={http?.auth?.mode === "required"} />
			</Page>
		);
	}
	// A phone shows the blocks; one that is only a draft yet has nowhere else to show.
	const known = detail.data;
	const board = (wrong?: Wrong) =>
		known && (
			<Page label={name}>
				<Board loaded={known} run={run.data ?? null} watching={false} runs={runs} search={search} change={change} wrong={wrong} />
				{header}
			</Page>
		);
	if (editable && !watching && !(phone && known)) return <EditPage id={id} file={detail.data?.workflow.file ?? fileOf(id)} last={run.data ?? null} tabs={tabs} search={search} change={change} served={known && board} />;
	if (!detail.data && !gone && !(editable && !runId)) {
		if (watching && search.run && run.isPending) return <Page label={name}>{header}</Page>;
		return (
			<Page label={name}>
				{header}
				<Trouble error={detail.error} retry={detail.refetch} />
			</Page>
		);
	}
	if (watching && !runId) {
		return (
			<Page label={name}>
				{header}
				<div className="page-mid">
					<Empty shape="hbbb" title={t("Nada rodou ainda")} />
				</div>
			</Page>
		);
	}
	if (watching && run.isError) {
		return (
			<Page label={name}>
				{header}
				<Trouble error={run.error} retry={run.refetch} />
			</Page>
		);
	}
	const loaded: WorkflowDetail = detail.data ?? { workflow: infoOf(id, gone ?? { name, trigger: {}, steps: [] }), definition: gone ?? { name, trigger: {}, steps: [] }, entries: [], links: [] };
	return (
		<Page label={name}>
			<Board loaded={loaded} run={run.data ?? null} watching={watching} runs={runs} search={search} change={change} wrong={trouble && { line: trouble.to.line }} />
			{header}
		</Page>
	);
}

/** A file with an error: what ran before it still runs. */
export interface Wrong {
	text?: string;
	line?: number;
}

interface BoardProps {
	wrong?: Wrong;
	loaded: WorkflowDetail;
	run: RunDetail | null;
	watching: boolean;
	runs: RunRow[];
	search: WorkflowSearch;
	change: (next: Partial<WorkflowSearch>, replace?: boolean) => void;
}

function Board({ loaded, run, watching, runs, search, change, wrong }: BoardProps) {
	const go = useNavigate();
	const phone = usePhone();
	const [hovered, setHovered] = useState<string | null>(null);
	const [zoom, setZoom] = useState(100);
	const handle = useRef<CanvasHandle | null>(null);
	const open = !!run && watching && isOpen(run.run.status);
	useLiveRun(run?.run.id, open);
	const now = useNow(open ? (run?.run.status === "running" ? 250 : 1000) : null);

	// An old run is drawn on the version it ran, not on the one of today.
	const old = watching && run?.workflow && (run.workflowIsCurrent === false || !loaded.entries.length) ? run.workflow : null;
	const graph = useMemo(() => {
		if (!old) return buildGraph(loaded);
		return buildGraph({ workflow: { ...loaded.workflow, triggers: infoOf(loaded.workflow.id, old).triggers }, definition: old, entries: entriesOf(old) });
	}, [loaded, old]);
	const wires = useMemo(() => layout(graph, () => ({ w: 1, h: 1 })).wires, [graph]);
	const play = useMemo(() => (run ? playOf(graph, wires, run, now) : null), [graph, wires, run, now]);
	const film = useFilm(watching ? play : null, run?.run.id);

	const openId = search.block && graph.blocks.has(search.block) ? search.block : null;
	const onOpen = useCallback((id: string | null) => change({ block: id ?? undefined }, true), [change]);
	const code = !watching && !!search.code;
	const lit = graph.blocks.get(hovered ?? openId ?? "");
	const rows = watching && play ? [...graph.blocks.values()].filter((block) => (block.kind === "step" || block.kind === "wait") && play.tracks.has(block.id)).length : 0;
	const insets = useMemo((): Insets => ({ top: 76, right: 28, left: 28 + (code ? CODE_WIDTH : 0), bottom: watching ? 150 + Math.min(rows, 7) * 24 : 88 }), [code, watching, rows]);

	const { playFrom } = film;
	const opened = useCallback(
		(block: Block): Opened => {
			const record = play?.records.get(block.id);
			if (watching && record) {
				const from = play?.tracks.get(block.id)?.start ?? 0;
				const child = record.steps.find((step) => step.childRunId)?.childRunId;
				const action: Opened["action"] = child
					? { icon: "right", text: t("Abrir execução"), run: () => go({ to: "/runs/$id", params: { id: child } }) }
					: { icon: "play", text: t("Ver daqui"), run: () => playFrom(from) };
				return { facts: ranFacts(block, record.steps, graph.blocks), action };
			}
			const facts: Fact[] = block.fields.map(([label, text]) => ({ label, text, fromData: readsData(block, text) }));
			if (block.when) facts.unshift({ label: t("só se"), text: block.when });
			if (block.undo) facts.push({ label: t("para desfazer"), text: block.undo });
			const calls = block.calls;
			return { facts, action: calls ? { icon: "right", text: t("Abrir workflow"), run: () => go({ to: "/w/$", params: { _splat: calls } }) } : undefined };
		},
		[play, watching, graph, go, playFrom],
	);
	const blocks = useMemo(() => [...graph.blocks.values()], [graph]);
	if (phone) {
		return (
			<div className="page-body scr">
				{watching && run && (
					<div className="phone-run">
						<RunName run={run} now={now} old={!!old} />
						<RunActions key={run.run.id} run={run.run} steps={run.steps} />
					</div>
				)}
				<BlockList graph={graph} play={watching ? play : null} openId={openId} opened={opened} onOpen={onOpen} />
			</div>
		);
	}

	return (
		<>
			<Canvas graph={graph} play={play} at={film.at} now={now} insets={insets} openId={openId} opened={opened} onOpen={onOpen} hovered={hovered} onHover={setHovered} onZoom={setZoom} handle={handle} />
			{code && <CodePanel workflow={loaded.workflow} definition={loaded.definition} blocks={blocks} lit={lit} draft={wrong?.text} wrong={wrong?.line} onPick={onOpen} onHover={setHovered} />}
			{watching && run && play ? (
				<div className="foot">
					<Timeline
						graph={graph}
						play={play}
						at={film.at ?? play.end}
						playing={film.playing}
						onPlay={film.toggle}
						onSeek={film.seek}
						hovered={hovered}
						onHover={setHovered}
						strip={<RunStrip runs={runs} value={run.run.id} onChange={(id) => change({ run: id }, true)} />}
					>
						<RunName run={run} now={now} old={!!old} />
						<RunActions key={run.run.id} run={run.run} steps={run.steps} before={runs.find((one) => one.id !== run.run.id && !isOpen(one.status) && one.startedAtMs < run.run.startedAtMs)?.id} />
					</Timeline>
				</div>
			) : (
				!watching && (
					<div className="foot foot-mid">
						{wrong && (
							<Toast
								color="red"
								action={
									!code && (
										<Button compact variant="secondary" icon="code" onClick={() => change({ code: true }, true)}>
											{t("Ver o erro")}
										</Button>
									)
								}
							>
								{!code && `${wrong.line ? t("O arquivo tem um erro na linha {line}", { line: wrong.line }) : t("O arquivo tem um erro")}. `}
								{t("Segue no ar o de antes")}
							</Toast>
						)}
						<div className="pan dock" role="toolbar" aria-label="Canvas">
							<Button icon="code" selected={code} onClick={() => change({ code: code ? undefined : true }, true)}>
								{t("Código")}
							</Button>
							<span className="dock-sep" />
							<Button icon="minus" label={t("Afastar")} onClick={() => handle.current?.zoom(0.8)} />
							<button type="button" className="m b" title={t("Ver tudo")} onClick={() => handle.current?.fit()} style={{ width: 60, padding: 0, fontSize: 13, fontWeight: 400 }}>
								{zoom}%
							</button>
							<Button icon="plus" label={t("Aproximar")} onClick={() => handle.current?.zoom(1.25)} />
						</div>
					</div>
				)
			)}
		</>
	);
}

/** Whether a value comes from another block: the blue mark of the field. */
const readsData = (block: Block, text: string) => block.reads.length > 0 && /^[\w-]+(\.[\w-]+)+$/.test(text);

function ranFacts(block: Block, steps: RunDetail["steps"], blocks: Map<string, Block>): Fact[] {
	const [step] = steps;
	if (!step) return [];
	const kept = (label: string, value: { kept: boolean; value?: unknown; why?: string; hidden?: boolean }): Fact => {
		if (value.hidden) return { label, text: t("sua chave não deixa ver") };
		if (!value.kept) return { label, text: value.why === "too_large" ? t("grande demais") : value.why === "sealed" ? t("cifrado com outra chave") : t("não guardado") };
		return { label, text: brief(value.value), whole: value.value ?? null };
	};
	if (block.kind === "wait") {
		return [
			{ label: t("Esperava"), text: step.event ?? t("o tempo passar") },
			step.state === "waiting" ? { label: t("Chegou"), text: t("nada ainda") } : kept(t("Chegou"), { ...step.output, value: (step.output.value as { payload?: unknown } | null)?.payload ?? step.output.value }),
			{ label: t("Prazo"), text: step.untilMs ? moment(step.untilMs) : t("sem prazo") },
		];
	}
	const facts: Fact[] = [];
	const many = steps.length > 1;
	const input = many ? { kept: steps.every((one) => one.input.kept), value: steps.map((one) => one.input.value) } : step.input;
	facts.push({ ...kept(t("Entrou"), input), fromData: block.reads.some((id) => blocks.has(id)) });
	if (step.error && !many) facts.push({ label: t("Erro"), text: step.error, whole: step.message ? { code: step.error, message: step.message } : undefined });
	else facts.push(kept(t("Saiu"), many ? { kept: steps.every((one) => one.output.kept), value: steps.map((one) => one.output.value) } : step.output));
	if (many) facts.push({ label: t("Vezes"), text: String(steps.length) });
	else facts.push({ label: t("Tentativas"), text: String(step.attempts) });
	if (block.undo) facts.push({ label: t("Para desfazer"), text: block.undo });
	return facts;
}

const NAME: Record<string, string> = { ok: "gtxt", run: "gtxt", wait: "t1", retry: "gtxt", undone: "atxt", fail: "rtxt", stuck: "rtxt", off: "t3" };

function RunName({ run: detail, now, old }: { run: RunDetail; now: number; old: boolean }) {
	const { run } = detail;
	const waits = detail.steps.find((step) => step.state === "waiting");
	const look = LOOK[run.status];
	const words = run.status === "waiting" && waits?.event ? t("Esperando {event}", { event: waits.event }) : run.status === "retrying" ? t("Tentando de novo") : WORD[run.status];
	// No block says it when the run ended before any of them: a field the request did not bring.
	const why = look === "fail" && !detail.steps.some((step) => step.state === "failed") ? (run.message ?? run.error) : undefined;
	const time = run.durationMs ?? Math.max(0, now - run.startedAtMs);
	return (
		<>
			<span className="m" style={{ fontSize: 15, fontWeight: 500, whiteSpace: "nowrap" }} title={run.id}>
				{runName(run)}
			</span>
			<span className="tl-state" style={{ color: tone(NAME[look] ?? "t1") }} title={run.error ?? undefined}>
				<Status look={look}>{words}</Status>
			</span>
			<span className="m" style={{ fontSize: 14, color: "var(--t3)", whiteSpace: "nowrap" }} title={moment(run.startedAtMs)}>
				{duration(time)}
			</span>
			{why && (
				<span className="tl-why cut" title={why}>
					{why}
				</span>
			)}
			{old && (
				<span className="tl-old">
					<Mark color="amber" size={7} />
					{t("versão anterior")}
				</span>
			)}
		</>
	);
}

const STRIP_COLOR: Record<string, string> = { ok: "runbar", run: "green", wait: "t1", retry: "red", undone: "amber", fail: "red", stuck: "red", off: "mb" };

function RunStrip({ runs, value, onChange }: { runs: RunRow[]; value: string; onChange: (id: string) => void }): ReactNode {
	const longest = Math.max(1, ...runs.map((run) => Math.log10(1 + (run.durationMs ?? 0))));
	return (
		<div role="group" aria-label={t("Últimas execuções")} className="strip">
			{runs.toReversed().map((run) => {
				const look = LOOK[run.status];
				const text = `${runName(run)}, ${ago(run.startedAtMs)}`;
				return (
					<button key={run.id} type="button" className={cx("rb", run.id === value && "on")} aria-label={text} aria-pressed={run.id === value} title={text} onClick={() => onChange(run.id)}>
						<span style={{ height: 8 + (Math.log10(1 + (run.durationMs ?? 0)) / longest) * 20, background: `var(--${STRIP_COLOR[look]})` }} />
					</button>
				);
			})}
		</div>
	);
}
