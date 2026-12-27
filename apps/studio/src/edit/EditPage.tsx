import { useMutation, useQueries, useQuery } from "@tanstack/react-query";
import { useLocation, useNavigate } from "@tanstack/react-router";
import { type ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiError } from "@/api/client";
import { useCan } from "@/api/hooks";
import type { RunDetail } from "@/api/types";
import { AskView } from "@/ask/AskView";
import { type Asking, type Picking, wordsAt } from "@/ask/door";
import { Canvas, type CanvasHandle, type Insets, type Sign, type Tools } from "@/canvas/Canvas";
import { entriesOf, infoOf } from "@/canvas/entries";
import { type Block, buildGraph } from "@/canvas/graph";
import { layout } from "@/canvas/layout";
import { playOf } from "@/canvas/play";
import type { Opened } from "@/canvas/sizes";
import { Button, Divider, Keys, MenuItem, type Place as At, Popover, Toast, cx } from "@/ds";
import { title } from "@/lib/format";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { PublishButton } from "@/publish/PublishButton";
import { useFilm } from "@/runs/useFilm";
import { Header, Page, Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { CODE_WIDTH, CodePanel } from "@/workflow/CodePanel";
import type { Wrong } from "@/workflow/WorkflowPage";
import type { WorkflowSearch } from "@/workflow/WorkflowPage";
import { type Made, PICKER, Picker } from "./Picker";
import { nodeOf, withStatuses } from "./statuses";
import { START_BLOCK, StartBlock, startOf } from "./StartBlock";
import { StartChoice } from "./StartChoice";
import { type Problem, type Tried, edits, tryDraft } from "./api";
import { type Changed, type Place, type Written, beside, change as edit, copyAfter, entryAt, entryOf, get, insert, insertCopy, kindOf, move, nameAfter, remove, unwrap, wrap, write } from "./change";
import { useData } from "./data";
import { BlockedDialog, ConfirmDialog, ConflictDialog, SaveDialog } from "./dialogs";
import { BlockForm, FORM_WIDTH, formHeight, rowsOf } from "./forms";
import { linesOf } from "./lines";
import { QUERY_BLOCK, QueryBlock } from "./QueryBlock";
import { queryOf } from "./sql";
import { runOn } from "./runOn";
import { TryPanel, type Typed, type With } from "./TryPanel";
import { useDraft, wrongLine } from "./useDraft";
import { fixOf, say as inWords } from "./words";

const COPIED = "blok-studio:copied";
const MAC = /Mac|iPhone|iPad/.test(navigator.platform);
const CTRL = MAC ? "⌘" : "Ctrl";

export interface EditPageProps {
	id: string;
	file: string;
	/** The last run that ended, for the values the blocks show. */
	last: RunDetail | null;
	/** What runs meanwhile, when the file cannot be read. */
	served?: (wrong: Wrong) => ReactNode;
	tabs: ReactNode;
	search: WorkflowSearch;
	change: (next: Partial<WorkflowSearch>, replace?: boolean) => void;
}

export function EditPage({ id, file, last, tabs, search, change, served }: EditPageProps) {
	const work = useDraft(file, true);
	const { definition } = work;
	const { folders, name } = split(id);
	const go = useNavigate();
	const say = useSay();
	const [picking, setPicking] = useState<Picking | null>(null);
	const [menu, setMenu] = useState<{ id: string; at: At } | null>(null);
	const [dialog, setDialog] = useState<"save" | "blocked" | null>(null);
	const can = useCan();
	const [running, setRunning] = useState(!!search.try);
	const askingNow = useLocation({ select: (location) => location.state.asking });
	const inWordsOpen = can.ask ? askingNow : undefined;
	const [hovered, setHovered] = useState<string | null>(null);
	const [zoom, setZoom] = useState(100);
	const [seen, setSeen] = useState<number | null>(null);
	const handle = useRef<CanvasHandle | null>(null);
	const [tried, setTried] = useState<{ run: Tried; of: string } | null>(null);
	/** The request typed in "Rodar com": the blocks read it, and the next try sends it again. */
	const [typed, setTyped] = useState<Typed | null>(null);
	const [asking, setAsking] = useState<{ effects: { step: string; node: string; effects: string[] }[]; again: () => void } | null>(null);

	// The empty place of a block still being chosen is on the canvas, not in the workflow.
	const ghost = useMemo((): Changed | null => {
		if (!definition || !picking) return null;
		if ("place" in picking) return insert(definition, picking.place, { "+new": true });
		if ("undoOf" in picking) return insert(definition, beside(picking.undoOf, "after"), { "+new": true });
		const swapped = write(definition, picking.swap, [], undefined);
		return { definition: edit(swapped, (copy) => Object.assign(clear(entryAt(copy, picking.swap)), { "+new": true })), at: picking.swap };
	}, [definition, picking]);
	const drawn = ghost?.definition ?? definition;
	const graph = useMemo(() => {
		if (!drawn) return null;
		const lines = linesOf(drawn);
		const made = buildGraph({ workflow: infoOf(id, drawn), definition: drawn, entries: entriesOf(drawn) });
		for (const block of made.blocks.values()) block.lines = lines.get(entryOf(block.id));
		return made;
	}, [drawn, id]);

	const run = tried?.run ?? last;
	const placed = useMemo(() => (run && graph ? runOn(run, graph) : null), [run, graph]);
	const wires = useMemo(() => (graph ? layout(graph, () => ({ w: 1, h: 1 })).wires : []), [graph]);
	const play = useMemo(() => (placed && graph ? playOf(graph, wires, placed, Date.now()) : null), [graph, wires, placed]);
	const film = useFilm(tried ? play : null, tried?.run.run.id);
	const { playFrom } = film;
	const triedId = tried?.run.run.id;
	useEffect(() => {
		if (triedId) playFrom(0);
	}, [triedId, playFrom]);

	const openId = ghost?.at ?? (search.block && graph?.blocks.has(search.block) ? search.block : null);
	const open = useCallback(
		(block: string | null) => {
			setPicking(null);
			change({ block: block ?? undefined }, true);
		},
		[change],
	);
	const groups = useData(definition, search.block ?? null, run, typed);
	const rules = useQuery(edits.rules()).data?.length ?? 0;
	const opened = search.block ? graph?.blocks.get(search.block) : undefined;
	const node = useQuery({ ...edits.node(opened?.node ?? ""), enabled: !!opened?.node && !opened.node.startsWith("workflows/") }).data;

	/** Puts a change in and opens the block it is about. */
	const put = useCallback(
		(made: Changed, show = true) => {
			work.change(made.definition);
			setPicking(null);
			setTried(null);
			change({ block: show ? (made.at ?? undefined) : undefined }, true);
		},
		[work.change, change],
	);

	const trying = useMutation<Tried, ApiError, With & { until?: string; confirm?: string[] }>({
		mutationFn: (what) => tryDraft({ file, text: work.text(), queries: work.texts(), auth: wantsAuth(definition) ? { subject: "studio" } : undefined, ...what }),
		onSuccess: (answer) => {
			setRunning(false);
			setTried({ run: answer, of: work.text() });
			const why = answer.stopped?.why;
			if (why === "event") say({ text: t("Parou esperando {value}", { value: answer.stopped?.at.split(":").pop() }) });
			if (why === "secret") say({ text: t("Parou: um passo lê um segredo que o pedido não tem mais"), color: "amber" });
			if (answer.run.status === "failed" || answer.run.status === "compensated") say({ text: answer.run.message ?? answer.run.error ?? t("Falhou"), color: "red" });
		},
		onError: (error, what) => {
			if (error.code === "needs_confirmation") {
				const effects = (error.body.effects ?? []) as { step: string; node: string; effects: string[] }[];
				setAsking({ effects, again: () => trying.mutate({ ...what, confirm: effects.map((one) => one.step) }) });
				return;
			}
			if (error.code === "draft_has_problems") {
				setRunning(false);
				return setSeen(0);
			}
			if (error.code === "no_request") return setRunning(true);
			say({ text: error.message, color: "red" });
		},
	});
	// Sent here from the tests, to see where a case goes.
	const { mutate: tryNow } = trying;
	const [arrived] = useState(search.case);
	const ready = !!definition;
	useEffect(() => {
		if (!ready || !arrived) return;
		change({ case: undefined }, true);
		tryNow({ case: arrived });
	}, [ready, arrived, change, tryNow]);
	const tryUntil = (block: Block | undefined) => {
		if (!block?.path) return setRunning(true);
		trying.mutate({ until: block.path, ...(typed ? { request: typed } : last ? { run: last.run.id } : {}) });
	};

	const { problems } = work;
	const unanswered = [...new Set(definition ? problems.flatMap((one) => (one.code === "missing-status" ? (nodeOf(definition, one.step) ?? []) : [])) : [])].filter((one) => !one.startsWith("workflows/"));
	const contracts = useQueries({ queries: unanswered.map((one) => edits.node(one)) });
	const contractOf = (one: string) => contracts[unanswered.indexOf(one)]?.data?.contract;
	const errors = problems.filter((problem) => problem.severity === "error");
	const placeOf = useCallback((problem: Problem): string => {
		if (!graph || !problem.at) return "start:0";
		for (let at = problem.at; at; at = at.slice(0, at.lastIndexOf("/"))) if (graph.blocks.has(at)) return at;
		return "start:0";
	}, [graph]);
	const signs = useMemo(() => {
		const all = new Map<string, Sign>();
		// A workflow just begun is not wrong yet.
		if (!definition?.steps.length) return all;
		for (const problem of problems) {
			const at = placeOf(problem);
			const before = all.get(at);
			if (before?.color === "red" || (before && problem.severity === "warning")) continue;
			all.set(at, { color: problem.severity === "error" ? "red" : "amber", text: at.startsWith("start:") ? undefined : inWords(problem), title: problem.message });
		}
		return all;
	}, [problems, placeOf, definition]);

	const askSave = () => {
		if (!work.dirty) return;
		setDialog(errors.length ? "blocked" : "save");
	};
	const saving = useMutation({
		mutationFn: work.save,
		onSuccess: (done) => {
			setDialog(null);
			if (done) say({ text: t("Salvo") });
		},
		onError: (error) => say({ text: error instanceof Error ? error.message : t("Não salvou"), color: "red" }),
	});

	const takeOut = (at: string) => {
		if (!definition) return;
		work.change(remove(definition, at));
		change({ block: undefined }, true);
		say({ text: t("Bloco tirado"), action: <Button compact variant="secondary" icon="undo" onClick={work.undo}>{t("Voltar|undo")}</Button> });
	};
	const copy = (at: string) => {
		if (!definition) return;
		sessionStorage.setItem(COPIED, JSON.stringify(entryAt(definition, entryOf(at))));
		say({ text: t("Copiado") });
	};
	const paste = (place?: Place) => {
		const text = sessionStorage.getItem(COPIED);
		if (!text || !definition) return;
		put(insertCopy(definition, place ?? endOf(definition), JSON.parse(text)), false);
	};
	const addAtEnd = () => {
		if (!definition) return;
		const from = search.block && !search.block.startsWith("start:") ? beside(search.block, "after") : endOf(definition);
		setPicking({ place: from });
	};

	const keys = useRef((_: KeyboardEvent) => {});
	keys.current = (event) => {
		// Nothing changes under what somebody is asking for.
		if (inWordsOpen) return;
		const target = event.target instanceof Element ? event.target : null;
		const inField = !!target?.closest("input, textarea, dialog, [role=menu], [role=dialog]");
		const ctrl = event.metaKey || event.ctrlKey;
		const key = event.key.toLowerCase();
		const held = target?.closest<HTMLElement>("[data-block]")?.dataset.block ?? search.block;
		const act = (what: () => void) => {
			event.preventDefault();
			what();
		};
		if (ctrl && key === "s") return act(askSave);
		if (event.key === "Escape" && picking) return act(() => setPicking(null));
		if (event.key === "Escape" && !inField && search.block) return act(() => open(null));
		if (inField) return;
		if (ctrl && key === "z") return act(event.shiftKey ? work.redo : work.undo);
		if (ctrl && key === "y") return act(work.redo);
		if (ctrl && key === "v") return act(() => paste(held && !held.startsWith("start:") ? beside(held, "after") : undefined));
		if (ctrl && key === "c" && held && !held.startsWith("start:") && !getSelection()?.toString()) return act(() => copy(held));
		if ((event.key === "Delete" || event.key === "Backspace") && held && !held.startsWith("start:")) return act(() => takeOut(held));
	};
	useEffect(() => {
		const hear = (event: KeyboardEvent) => keys.current(event);
		addEventListener("keydown", hear);
		return () => removeEventListener("keydown", hear);
	}, []);

	const code = !!search.code;
	const insets = useMemo((): Insets => ({ top: 84, right: 28, left: 28 + (code ? CODE_WIDTH : 0), bottom: 96 }), [code]);
	const blocks = useMemo(() => [...(graph?.blocks.values() ?? [])], [graph]);
	const tools = useMemo(
		(): Tools => ({
			signs,
			onPlace: (place) => setPicking({ place }),
			onMove: (at, place) => {
				if (!definition) return;
				const made = move(definition, at, place);
				work.change(made.definition);
				change({ block: undefined }, true);
			},
			onMenu: (block, at) => setMenu({ id: block, at: { left: Math.min(at.x, innerWidth - 250), top: Math.min(at.y, innerHeight - 400) } }),
		}),
		[signs, definition, work.change, change],
	);

	const header = (
		<Header
			path={folders.map(title)}
			title={name}
			middle={tabs}
			right={
				definition && (
					<>
						{work.dirty ? (
							<Button variant="primary" onClick={askSave}>
								{t("Salvar")}
							</Button>
						) : (
							<PublishButton otherwise={<Button disabled variant="secondary">{t("Salvo")}</Button>} />
						)}
					</>
				)
			}
		/>
	);
	if (work.error && !definition) {
		return (
			<Page label={name}>
				{header}
				<Trouble error={work.error} retry={() => location.reload()} />
			</Page>
		);
	}
	if (work.broken !== null) {
		if (served) return served({ text: work.broken, line: wrongLine(work.broken) });
		return (
			<Page label={name}>
				{header}
				<Trouble error={new ApiError(422, "broken", t("O arquivo não é um JSON válido"))} retry={() => location.reload()} />
			</Page>
		);
	}
	if (!definition || !graph) return <Page label={name}>{header}</Page>;
	const askInWords = can.ask
		? (asking: Asking) => {
				setPicking(null);
				go({ to: "/w/$", params: { _splat: id }, search: { ...search, block: undefined }, state: { asking }, replace: true });
			}
		: undefined;
	const askHere = askInWords && (() => askInWords({}));
	if (inWordsOpen) {
		return (
			<AskView
				id={id}
				name={name}
				file={file}
				definition={definition}
				header={<Header path={folders.map(title)} title={name} />}
				asking={inWordsOpen}
				onClose={() => open(null)}
				onTake={(next) => put({ definition: next, at: null }, false)}
			/>
		);
	}
	if (!Object.keys(definition.trigger).length && !definition.steps.length && !definition.input) {
		return (
			<Page label={name}>
				{header}
				<StartChoice
					onAsk={askHere}
					name={id.replace(/^workflows\//, "").split("@")[0] ?? name}
					onChoose={(trigger, more) => {
						work.change({ ...definition, ...more, trigger });
						if ("http" in trigger || "cron" in trigger || "queue" in trigger || "stream" in trigger || "channel" in trigger) change({ block: "start:0" }, true);
					}}
				/>
			</Page>
		);
	}

	const openedOf = (block: Block): Opened => {
		if (block.kind === "new") {
			const choose = ({ entry, contract }: Made) => {
				if (!picking) return;
				const answering = (made: Changed): Changed => ({ ...made, definition: withStatuses(made.definition, entry, contract) });
				if ("place" in picking) return put(answering(insert(definition, picking.place, entry)));
				if ("undoOf" in picking) {
					const step = entryAt(definition, picking.undoOf);
					const made = { ...entry, name: t("desfazer-{name}", { name: String(step.name ?? t("passo")) }) };
					return put({ definition: write(definition, picking.undoOf, ["undo"], [made]), at: picking.undoOf });
				}
				const old = entryAt(definition, picking.swap);
				const kept = entry.node && old.node ? { ...old, name: nameAfter(definition, old, entry), node: entry.node, inputs: { ...(entry.inputs as Written), ...sameFields(old.inputs, entry.inputs) } } : entry;
				put(answering({ definition: edit(definition, (one) => Object.assign(clear(entryAt(one, picking.swap)), kept)), at: picking.swap }));
			};
			return { facts: [], form: { ...PICKER, body: <Picker definition={definition} own={id} only={picking && "undoOf" in picking ? "step" : undefined} onChoose={choose} onAsk={askInWords && picking ? (words) => askInWords({ words: wordsAt(definition, picking, words) }) : undefined} onClose={() => setPicking(null)} /> } };
		}
		if (block.kind === "step" && queryOf(entryAt(definition, entryOf(block.id))) !== undefined) {
			const body = (
				<QueryBlock
					key={block.id}
					at={block.id}
					workflow={id}
					definition={definition}
					written={work.queries}
					groups={groups}
					step={run?.steps.find((one) => one.path === block.path)}
					tried={!!tried}
					onChange={work.change}
					onTry={can.try ? () => tryUntil(block) : undefined}
					trying={trying.isPending}
					onPickUndo={() => setPicking({ undoOf: entryOf(block.id) })}
				/>
			);
			return { facts: [], form: { ...QUERY_BLOCK, body } };
		}
		const start = startOf(definition, block.id);
		if (start) {
			const brought = (typed ?? (run?.run.input.kept ? run.run.input.value : null)) as { body?: unknown; query?: unknown } | null;
			return { facts: [], form: { ...START_BLOCK, body: <StartBlock key={block.id} at={block.id} start={start} definition={definition} groups={groups} brought={brought?.[start.where]} onChange={work.change} /> } };
		}
		const rows = rowsOf(definition, block.id, node?.contract.input, rules);
		return {
			facts: [],
			form: {
				w: FORM_WIDTH,
				h: formHeight(rows),
				body: (
					<BlockForm
						key={block.id}
						at={block.id}
						definition={definition}
						groups={groups}
						onChange={work.change}
						onTry={can.try && block.kind === "step" ? () => tryUntil(block) : undefined}
						trying={trying.isPending}
						onPickUndo={() => setPicking({ undoOf: entryOf(block.id) })}
					/>
				),
			},
		};
	};

	const chosen = menu ? graph.blocks.get(menu.id) : undefined;
	const chosenKind = menu ? kindOf(entryAt(definition, entryOf(menu.id))) : "step";
	const from = (what: () => void) => () => {
		setMenu(null);
		what();
	};
	const current = seen === null ? undefined : problems[seen % Math.max(1, problems.length)];
	const next = () => {
		const index = seen === null ? 0 : (seen + 1) % problems.length;
		const problem = problems[index];
		setSeen(index);
		if (problem) open(placeOf(problem));
	};
	const fix = current && fixOf(current, definition, contractOf);
	/** One press mends all the problems of a kind: ten errors with no answer are one question. */
	const mend = () => {
		if (!current) return;
		let mended = definition;
		for (const problem of problems) if (problem.code === current.code) mended = fixOf(problem, mended, contractOf)?.definition ?? mended;
		work.change(mended);
		setSeen(null);
	};
	const some = (many: number, one: string, more: string) => (many ? `${many} ${many === 1 ? one : more}` : "");

	return (
		<Page label={name}>
			<Canvas
				graph={graph}
				play={play}
				at={film.at}
				now={0}
				insets={insets}
				openId={openId}
				opened={openedOf}
				onOpen={open}
				hovered={hovered}
				onHover={setHovered}
				onZoom={setZoom}
				handle={handle}
				tools={tools}
			/>
			{code && <CodePanel workflow={infoOf(id, definition)} definition={definition} draft={work.text()} blocks={blocks} lit={graph.blocks.get(hovered ?? openId ?? "")} onPick={open} onHover={setHovered} />}
			{header}
			<div className="foot foot-mid" style={{ gap: 12 }}>
				{running && can.try && (
					<TryPanel
						workflow={id}
						last={last}
						definition={definition}
						typed={typed}
						onClose={() => setRunning(false)}
						onRun={(what) => {
							setTyped(what.request ?? null);
							trying.mutate(what);
						}}
					/>
				)}
				{!(running && can.try) && !picking && definition.steps.length > 0 && work.checked && problems.length > 0 && (
					<Toast
						color={errors.length ? "red" : "amber"}
						action={
							<span style={{ display: "flex", gap: 6 }}>
								{fix && (
									<Button compact variant="secondary" icon="check" onClick={mend}>
										{fix.text}
									</Button>
								)}
								<Button compact variant="secondary" icon="right" onClick={next}>
									{seen === null ? t("Ver") : t("Próximo")}
								</Button>
							</span>
						}
					>
						{current ? <span className="cut" style={{ maxWidth: 360 }} title={current.message}>{inWords(current)}</span> : [some(errors.length, t("erro"), t("erros")), some(problems.length - errors.length, t("aviso"), t("avisos"))].filter(Boolean).join(", ")}
					</Toast>
				)}
				<div className="pan dock" role="toolbar" aria-label="Canvas">
					{can.try && (
						<Button variant="primary" icon="play" disabled={trying.isPending || !definition.steps.length} onClick={() => setRunning(!running)}>
							{trying.isPending ? t("Rodando") : t("Rodar")}
						</Button>
					)}
					<Button icon="plus" onClick={addAtEnd}>
						{t("Bloco")}
					</Button>
					<Button icon="code" selected={code} onClick={() => change({ code: code ? undefined : true }, true)}>
						{t("Código")}
					</Button>
					{askHere && (
						<Button icon="pen" onClick={askHere}>
							{t("Pedir")}
						</Button>
					)}
					<span className="dock-sep" />
					<Button icon="undo" label={t("Voltar|undo")} disabled={!work.canUndo} onClick={work.undo} />
					<span style={{ display: "flex", transform: "scaleX(-1)" }}>
						<Button icon="undo" label={t("Refazer")} disabled={!work.canRedo} onClick={work.redo} />
					</span>
					<span className="dock-sep" />
					<Button icon="minus" label={t("Afastar")} onClick={() => handle.current?.zoom(0.8)} />
					<button type="button" className={cx("m b")} title={t("Ver tudo")} onClick={() => handle.current?.fit()} style={{ width: 60, padding: 0, fontSize: 13, fontWeight: 400 }}>
						{zoom}%
					</button>
					<Button icon="plus" label={t("Aproximar")} onClick={() => handle.current?.zoom(1.25)} />
				</div>
			</div>
			{menu && chosen && (
				<Popover label={t("Mais de {name}", { name: chosen.name })} at={menu.at} width={240} onClose={() => setMenu(null)}>
					{chosen.kind !== "transaction" && (
						<MenuItem icon="edit" onClick={from(() => open(menu.id))} right={<Keys keys={["↵"]} />}>
							{t("Abrir")}
						</MenuItem>
					)}
					{can.try && chosen.path && chosen.kind === "step" && (
						<MenuItem icon="play" onClick={from(() => tryUntil(chosen))}>
							{t("Rodar até aqui")}
						</MenuItem>
					)}
					<MenuItem icon="copy" onClick={from(() => copy(menu.id))} right={<Keys keys={[CTRL, "C"]} />}>
						{t("Copiar")}
					</MenuItem>
					<MenuItem icon="copy" onClick={from(() => put(copyAfter(definition, menu.id), false))}>
						{t("Duplicar")}
					</MenuItem>
					{chosenKind === "step" && (
						<>
							<MenuItem icon="refresh" onClick={from(() => setPicking({ swap: menu.id }))}>
								{t("Trocar por outro")}
							</MenuItem>
							<MenuItem icon="flow" onClick={from(() => setPicking({ place: { list: `${menu.id}/+beside`, index: 1 } }))}>
								{t("Rodar outro junto")}
							</MenuItem>
							{!menu.id.includes("/steps/", 1) || !isInTransaction(definition, menu.id) ? (
								<MenuItem icon="lock" onClick={from(() => put(wrap(definition, menu.id), false))}>
									{t("Pôr em transação")}
								</MenuItem>
							) : null}
							<MenuItem icon="minus" onClick={from(() => work.change(write(definition, menu.id, ["off"], chosen.off ? undefined : true)))}>
								{chosen.off ? t("Ligar") : t("Desligar")}
							</MenuItem>
						</>
					)}
					{chosenKind === "transaction" && (
						<MenuItem icon="lock" onClick={from(() => work.change(unwrap(definition, menu.id)))}>
							{t("Desfazer a transação")}
						</MenuItem>
					)}
					<Divider />
					<MenuItem icon="code" onClick={from(() => change({ code: true, block: chosen.kind === "transaction" ? undefined : menu.id }, true))}>
						{t("Ver código")}
					</MenuItem>
					{chosen.calls && (
						<MenuItem icon="right" onClick={from(() => go({ to: "/w/$", params: { _splat: chosen.calls ?? "" } }))}>
							{t("Abrir workflow")}
						</MenuItem>
					)}
					<Divider />
					<MenuItem icon="trash" danger onClick={from(() => takeOut(menu.id))} right={<Keys keys={["⌫"]} />}>
						{t("Tirar")}
					</MenuItem>
				</Popover>
			)}
			{dialog === "save" && <SaveDialog name={name} saved={work.saved} now={definition} queries={work.queries} busy={saving.isPending} onClose={() => setDialog(null)} onSave={() => saving.mutate()} />}
			{dialog === "blocked" && (
				<BlockedDialog
					problems={errors}
					onClose={() => setDialog(null)}
					onSee={() => {
						setDialog(null);
						next();
					}}
				/>
			)}
			{work.conflict && <ConflictDialog conflict={work.conflict} mine={definition} queries={work.queries} onTake={work.take} />}
			{asking && (
				<ConfirmDialog
					effects={asking.effects}
					onClose={() => setAsking(null)}
					onYes={() => {
						asking.again();
						setAsking(null);
					}}
				/>
			)}
		</Page>
	);
}

/** Empties an object in place: its list keeps holding it. */
function clear(entry: Written): Written {
	for (const key of Object.keys(entry)) delete entry[key];
	return entry;
}

const endOf = (definition: { steps: unknown[] }): Place => ({ list: "/steps", index: definition.steps.length });

/** What two nodes call by the same name stays filled in. */
function sameFields(old: unknown, now: unknown): Written {
	const [before, after] = [(old ?? {}) as Written, (now ?? {}) as Written];
	return Object.fromEntries(Object.entries(before).filter(([name]) => name in after));
}

const isInTransaction = (definition: object, at: string) => {
	const parent = at.replace(/\/steps\/\d+$/, "");
	return parent !== at && parent !== "" && "transaction" in ((get(definition, parent) ?? {}) as Written);
};

const wantsAuth = (definition: { trigger: Record<string, unknown> } | null) => ((definition?.trigger.http as Written | undefined)?.auth as Written | undefined)?.mode === "required";
