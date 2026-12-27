import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useRouterState } from "@tanstack/react-router";
import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { idPath, v1 } from "@/api/client";
import { queries, useAbout, useCan } from "@/api/hooks";
import type { WorkflowInfo } from "@/api/types";
import { Button, Divider, Empty, Icon, Keys, Logo, Mark, MenuItem, Mono, type Place, Popover, Search, Skeleton, below, cx, type Tone } from "@/ds";
import { useBroken } from "@/connections/api";
import { edits } from "@/edit/api";
import { drafted, folderOf } from "@/edit/names";
import { PublishRow } from "@/publish/PublishButton";
import { useWaiting, withWaiting } from "@/publish/api";
import { useFiles } from "@/edit/useFiles";
import { useDoor } from "@/find/Doors";
import { MOD } from "@/find/Shortcuts";
import { title } from "@/lib/format";
import { t } from "@/lib/lang";
import { type Folder, split, tree } from "@/lib/names";
import { useStored } from "@/lib/stored";
import { Notices } from "@/notices/Notices";
import { useNotices } from "@/notices/api";
import { useDead } from "@/queues/api";
import { type StartShape, lookOf } from "@/lib/triggers";
import { type News, newsOf } from "./news";
import { AREAS, hasPlace } from "./areas";
import { useSay } from "./Toasts";
import { useNarrow, useTheme } from "./phone";
import { useSignOut } from "./SignIn";

/** From this many workflows on, the list has a search of its own. */
const MANY = 24;

function Glyph({ shape, live }: { shape: StartShape; live: boolean }) {
	const color = live ? "var(--green)" : "var(--port)";
	const line = { fill: "none", stroke: color };
	return (
		<span className="gl">
			<svg aria-hidden="true" width={16} height={16} viewBox="0 0 18 18">
				{shape === "clock" && (
					<>
						<circle cx={9} cy={9} r={6} strokeWidth={2.5} style={line} />
						<path d="M9 6v3l2 1.3" strokeWidth={1.8} strokeLinecap="round" style={line} />
					</>
				)}
				{shape === "bars" && [2.5, 7.25, 12].map((y) => <rect key={y} x={2} y={y} width={14} height={3.5} rx={1.3} fill={color} />)}
				{shape === "hex" && <path fill={color} d="M8 1.3a2 2 0 0 1 2 0l5 2.9a2 2 0 0 1 1 1.7v6.2a2 2 0 0 1-1 1.7l-5 2.9a2 2 0 0 1-2 0l-5-2.9a2 2 0 0 1-1-1.7V5.9a2 2 0 0 1 1-1.7z" />}
			</svg>
		</span>
	);
}

const NEWS: Record<News, string> = { failed: t("Falhou"), stuck: t("Presa"), running: t("Rodando") };

function NewsMark({ news }: { news: News }) {
	return (
		<span role="img" aria-label={NEWS[news]} title={NEWS[news]} className="news">
			{news === "failed" && <Mark color="red" size={8} />}
			{news === "stuck" && (
				<svg aria-hidden="true" width={14} height={14} viewBox="0 0 14 14" fill="none" strokeLinejoin="round">
					<path d="M7 1.5L13 12H1z" strokeWidth={1.6} stroke="var(--red)" />
				</svg>
			)}
			{news === "running" && (
				<svg aria-hidden="true" className="spin" width={14} height={14} viewBox="0 0 14 14" fill="none" strokeWidth={2} strokeLinecap="round">
					<circle cx={7} cy={7} r={5} stroke="var(--mb)" />
					<path d="M7 2a5 5 0 0 1 5 5" stroke="var(--green)" />
				</svg>
			)}
		</span>
	);
}

/** `onClose`: it is the drawer of a phone. */
export function Sidebar({ onClose }: { onClose?: () => void }) {
	const path = useRouterState({ select: (state) => state.location.pathname });
	const about = useAbout().data;
	const [small, setMin] = useStored<boolean>("sidebar-small", false);
	const min = (useNarrow() || small) && !onClose;
	const { theme, turn } = useTheme();
	const door = useDoor();
	const unread = useNotices().data?.unread ?? 0;
	const [notices, setNotices] = useState<Place | null>(null);
	const [account, setAccount] = useState<Place | null>(null);
	const stuck = useQuery(queries.count({ status: "stuck" })).data?.total ?? 0;
	const dead = useDead();
	const broken = useBroken();
	const signOut = useSignOut();
	const name = about?.app ?? "Studio";
	return (
		<aside className={cx("sd gp", min && "min", onClose && "tc")} aria-label={t("Barra lateral")}>
			<div className="sd-top">
				{min ? (
					<button type="button" className="sn" aria-label={t("Abrir a barra")} onClick={() => setMin(false)}>
						<Logo width={34} />
					</button>
				) : (
					<>
						<Link to="/map" className="sd-app">
							<Logo width={34} />
							<span className="cut">{name}</span>
						</Link>
						{onClose ? <SideButton icon="x" label={t("Fechar a barra")} onClick={onClose} /> : <SideButton icon="side" label={t("Recolher a barra")} onClick={() => setMin(true)} />}
					</>
				)}
			</div>
			<div className="sd-find">
				<button type="button" className="sn" aria-label={t("Buscar")} title={min ? t("Buscar") : undefined} onClick={() => door("find")}>
					<Icon name="search" />
					{!min && (
						<>
							<span className="nm">{t("Buscar")}</span>
							<Mono color="t3" size={12}>
								{MOD} K
							</Mono>
						</>
					)}
				</button>
			</div>
			<nav aria-label="App" className="sd-nav">
				{AREAS.filter((area) => hasPlace(about, area.to)).map((area) => {
					const on = [area.to, ...("also" in area ? area.also : [])].some((place) => path === place || path.startsWith(`${place}/`));
					const problems = { "/runs": stuck, "/queues": dead, "/connections": broken }[area.to as string] ?? 0;
					return (
						<Link key={area.to} to={area.to} className={cx("sn", on && "on")} aria-label={area.name} title={min ? area.name : undefined} aria-current={on ? "page" : undefined}>
							<Icon name={area.icon} size={17} />
							{!min && <span className="nm">{area.name}</span>}
							{problems > 0 && (min ? <span className="bd"><Mark color="red" size={7} /></span> : <Mono color="rtxt" size={12}>{problems}</Mono>)}
						</Link>
					);
				})}
			</nav>
			{min ? <div style={{ flex: 1 }} /> : <Workflows path={path} />}
			<PublishRow small={min} />
			<div className="ft">
				<Link to="/settings" className={cx("sb", path.startsWith("/settings") && "on")} aria-label={t("Ajustes")} title={t("Ajustes")}>
					<Icon name="gear" size={17} />
				</Link>
				<span className="ft-news">
					<SideButton
						icon="bell"
						label={unread ? t("Avisos, {unread} sem ler", { unread }) : t("Avisos|notices")}
						onClick={(event) => setNotices(min ? { left: 72, bottom: 12 } : { left: event.currentTarget.getBoundingClientRect().left - 44, bottom: 64 })}
					/>
					{unread > 0 && <Mark color="red" size={7} />}
				</span>
				<SideButton icon="sun" label={theme === "dark" ? t("Usar o tema claro") : t("Usar o tema escuro")} onClick={turn} />
				<SideButton icon="user" label={t("Sua conta")} onClick={(event) => setAccount({ left: event.currentTarget.getBoundingClientRect().left, bottom: 64 })} />
			</div>
			{notices && <Notices at={notices} onClose={() => setNotices(null)} />}
			{account && (
				<Popover label={t("Sua conta")} at={account} width={220} onClose={() => setAccount(null)}>
					<div style={{ padding: "8px 10px", fontSize: 13, lineHeight: "18px", color: "var(--t3)" }}>
						{about?.can?.edit ? t("Pode editar") : about?.can?.operate ? t("Pode operar") : t("Só vê")}
						<br />
						BLOK {about?.blok}
					</div>
					{about?.signIn && !about.ticketsFrom && (
						<>
							<Divider />
							<MenuItem icon="out" onClick={signOut}>
								{t("Sair|session")}
							</MenuItem>
						</>
					)}
				</Popover>
			)}
		</aside>
	);
}

function SideButton(p: { icon: Parameters<typeof Icon>[0]["name"]; label: string; className?: string; onClick: (event: React.MouseEvent<HTMLButtonElement>) => void }) {
	return (
		<button type="button" className={cx("sb", p.className)} aria-label={p.label} title={p.label} onClick={p.onClick}>
			<Icon name={p.icon} size={17} />
		</button>
	);
}

function Section({ name, right, children }: { name: string; right?: ReactNode; children: ReactNode }) {
	return (
		<>
			<div className="sl">
				<span>{name}</span>
				{right}
			</div>
			{children}
		</>
	);
}

function Workflows({ path }: { path: string }) {
	const { data, isError, isPending, refetch } = useQuery(queries.workflows());
	const can = useCan();
	const cache = useQueryClient();
	const go = useNavigate();
	const drafts = useQuery({ ...edits.drafts(), enabled: can.edit }).data;
	const recent = useQuery(queries.runs({ limit: 100 })).data?.runs;
	const stuck = useQuery(queries.runs({ status: "stuck", limit: 100 }, 15_000)).data?.runs;
	const news = useMemo(() => newsOf(recent ?? [], stuck ?? []), [recent, stuck]);
	const [open, setOpen] = useStored<string[]>("folders", []);
	const [stars, setStars] = useStored<string[]>("stars", []);
	const [words, setWords] = useState("");
	const [menu, setMenu] = useState<{ at: Place; workflow?: WorkflowInfo; folder?: Folder; moving?: boolean } | null>(null);
	const [made] = useStored<string[]>("new-folders", []);
	const [over, setOver] = useState<string | null>(null);
	const carried = useRef<WorkflowInfo | null>(null);
	const say = useSay();

	const waiting = useWaiting();
	const all = useMemo(() => {
		const known = withWaiting(data ?? [], waiting);
		return [...known, ...drafted(drafts ?? [], known)];
	}, [data, drafts, waiting]);
	const chosen = path.startsWith("/w/") ? decodeURIComponent(path.slice(3)) : undefined;
	const found = words ? all.filter((one) => one.id.toLowerCase().includes(words.toLowerCase())) : all;
	const root = useMemo(() => tree(found, words ? [] : made), [found, words, made]);
	const files = useFiles(all, chosen);
	const pause = useMutation({
		mutationFn: (workflow: WorkflowInfo) => v1<unknown>(`/pauses/${idPath(workflow.id)}`, { method: workflow.paused ? "DELETE" : "PUT" }),
		onSuccess: (_, workflow) => {
			for (const key of ["workflows", "workflow", "map"]) cache.invalidateQueries({ queryKey: [key] });
			say({ text: workflow.paused ? t("Voltou a rodar") : t("Parado: nada novo começa") });
		},
		onError: (error) => say({ text: error.message, color: "red" }),
	});

	const ask = useRef(files.ask);
	ask.current = files.ask;
	useEffect(() => {
		if (!can.edit) return;
		const press = (event: KeyboardEvent) => {
			if (event.metaKey || event.ctrlKey || event.altKey || (event.target instanceof Element && event.target.closest("input, textarea, dialog, [role=menu]"))) return;
			if (event.key === "n") {
				event.preventDefault();
				ask.current({ what: "new", folder: chosen ? folderOf(chosen) : "" });
			}
		};
		addEventListener("keydown", press);
		return () => removeEventListener("keydown", press);
	}, [can.edit, chosen]);

	if (isPending) {
		return (
			<div className="sd-list" aria-busy="true">
				<Section name="Workflows">
					{[90, 120, 70, 104, 84].map((width) => (
						<div key={width} className="sn">
							<Skeleton width={18} height={14} />
							<Skeleton width={width} />
						</div>
					))}
				</Section>
			</div>
		);
	}
	if (!all.length) {
		return (
			<div className="sd-list">
				<Section name="Workflows">
					<Empty
						shape="hbb"
						scale={1}
						at={isError ? 1 : undefined}
						state={isError ? "fail" : undefined}
						title={isError ? t("A lista não carregou") : t("Nenhum workflow")}
						action={
							isError ? (
								<Button variant="secondary" compact icon="refresh" onClick={() => refetch()}>
									{t("Tentar de novo")}
								</Button>
							) : (
								can.edit && (
									<Button variant="secondary" compact icon="plus" onClick={() => files.ask({ what: "new", folder: "" })}>
										{t("Criar")}
									</Button>
								)
							)
						}
					/>
				</Section>
				{files.dialog}
			</div>
		);
	}

	const item = (workflow: WorkflowInfo) => (
		<Item
			key={workflow.id}
			workflow={workflow}
			news={news.get(workflow.id)}
			on={workflow.id === chosen}
			onMore={(element) => setMenu({ at: below(element, 220), workflow })}
			onRename={can.edit ? () => files.ask({ what: "rename", workflow }) : undefined}
			onCarry={
				can.edit
					? (going) => {
							carried.current = going ? workflow : null;
							if (!going) setOver(null);
						}
					: undefined
			}
		/>
	);
	/** The folders of the workflow on the page are open, whatever was chosen before. */
	const held = new Set(chosen ? split(chosen).folders.map((_, index, list) => list.slice(0, index + 1).join("/")) : []);
	const only = root.folders.length + root.workflows.length === 1;
	const list = (folder: Folder): ReactNode => (
		<>
			{folder.workflows.map(item)}
			{folder.folders.map((inside) => {
				const shown = !!words || only || held.has(inside.path) || open.includes(inside.path);
				return (
					<div key={inside.path} {...into(inside.path)}>
						<div className={cx("sn", over === inside.path && "on")}>
						<button
							type="button"
							className="sn-open"
							aria-expanded={shown}
							onClick={() => setOpen(open.includes(inside.path) ? open.filter((one) => one !== inside.path) : [...open, inside.path])}
						>
							<span style={{ width: 18, display: "grid", placeItems: "center" }}>
								<span className={cx("ar", shown && "op")}>
									<Icon name="right" size={14} />
								</span>
							</span>
							<span className="nm">{title(inside.name)}</span>
							<Mono color="t3" size={12}>
								{inside.total}
							</Mono>
						</button>
						{can.edit && <SideButton icon="more" label={t("Mais de {name}", { name: title(inside.name) })} className="mo" onClick={(event) => setMenu({ at: below(event.currentTarget, 220), folder: inside })} />}
						</div>
						{shown && <div className="sf">{list(inside)}</div>}
					</div>
				);
			})}
		</>
	);
	/** Where a workflow being carried may be let go. */
	function into(folder: string) {
		return {
			onDragOver: (event: React.DragEvent) => {
				if (!carried.current) return;
				event.preventDefault();
				event.stopPropagation();
				setOver(folder);
			},
			onDrop: (event: React.DragEvent) => {
				if (!carried.current) return;
				event.preventDefault();
				event.stopPropagation();
				files.move(carried.current, folder);
				carried.current = null;
				setOver(null);
			},
		};
	}
	const starred = all.filter((one) => stars.includes(one.id));
	return (
		<div className="sd-list scr">
			{starred.length > 0 && (
				<Section name={t("Favoritos")}>
					<div className="fl">{starred.map(item)}</div>
				</Section>
			)}
			<div {...into("")} style={{ minHeight: "60%" }}>
			<Section
				name="Workflows"
				right={can.edit && <SideButton icon="plus" label={t("Criar")} onClick={(event) => setMenu({ at: below(event.currentTarget, 220) })} />}
			>
				{all.length > MANY && (
					<div style={{ padding: "0 0 6px" }}>
						<Search value={words} onChange={setWords} placeholder={t("Buscar workflow")} width="100%" />
					</div>
				)}
				{list(root)}
				{!found.length && <div className="sn">{t("Nada com esse nome")}</div>}
			</Section>
			</div>
			{menu && (
				<Popover label={menu.workflow ? t("Mais de {name}", { name: split(menu.workflow.id).name }) : (menu.folder?.name ?? t("Criar"))} at={menu.at} width={220} onClose={() => setMenu(null)}>
					<div onClick={() => setMenu((now) => (now === menu ? null : now))}>{menu.workflow ? menu.moving ? places(menu.workflow) : actions(menu.workflow, menu.at) : menu.folder ? folderActions(menu.folder) : create()}</div>
				</Popover>
			)}
			{files.dialog}
		</div>
	);

	function create() {
		return (
			<>
				<MenuItem icon="flow" right={<Keys keys={["N"]} />} onClick={() => files.ask({ what: "new", folder: chosen ? folderOf(chosen) : "" })}>
					Workflow
				</MenuItem>
				<MenuItem icon="folder" onClick={() => files.ask({ what: "folder" })}>
					{t("Pasta")}
				</MenuItem>
			</>
		);
	}

	function folderActions(folder: Folder) {
		return (
			<>
				<MenuItem icon="plus" onClick={() => files.ask({ what: "new", folder: folder.path })}>
					{t("Workflow aqui")}
				</MenuItem>
				<MenuItem icon="edit" onClick={() => files.ask({ what: "renameFolder", folder: folder.path })}>
					{t("Mudar o nome")}
				</MenuItem>
				<Divider />
				<MenuItem icon="trash" danger onClick={() => files.ask({ what: "deleteFolder", folder: folder.path, total: folder.total })}>
					{t("Apagar")}
				</MenuItem>
			</>
		);
	}

	function places(workflow: WorkflowInfo) {
		const from = folderOf(workflow.id);
		return ["", ...files.folders].map((folder) => (
			<MenuItem key={folder} icon="folder" selected={folder === from} onClick={() => files.move(workflow, folder)}>
				<span className="cut">{folder ? folder.split("/").map(title).join(" / ") : t("Fora de pastas")}</span>
			</MenuItem>
		));
	}

	function actions(workflow: WorkflowInfo, at: Place) {
		const { id, file } = workflow;
		const starredNow = stars.includes(id);
		return (
			<>
				<MenuItem icon="star" onClick={() => setStars(starredNow ? stars.filter((one) => one !== id) : [...stars, id])}>
					{starredNow ? t("Tirar dos favoritos") : t("Favoritar")}
				</MenuItem>
				{can.edit && (
					<>
						{can.try && (
							<MenuItem icon="play" onClick={() => go({ to: "/w/$", params: { _splat: id }, search: { try: true } })}>
								{t("Rodar")}
							</MenuItem>
						)}
						<MenuItem icon="edit" right={<Keys keys={["F2"]} />} onClick={() => files.ask({ what: "rename", workflow })}>
							{t("Mudar o nome")}
						</MenuItem>
						<MenuItem icon="copy" onClick={() => files.copy(workflow)}>
							{t("Duplicar")}
						</MenuItem>
						<MenuItem icon="folder" right={<Icon name="right" size={14} />} onClick={() => setTimeout(() => setMenu({ at, workflow, moving: true }))}>
							{t("Mover para")}
						</MenuItem>
					</>
				)}
				{file && (
					<MenuItem
						icon="file"
						onClick={() =>
							navigator.clipboard.writeText(file).then(
								() => say({ text: t("Caminho copiado") }),
								() => say({ text: t("O navegador não deixou copiar"), color: "red" }),
							)
						}
					>
						{t("Copiar o caminho")}
					</MenuItem>
				)}
				{(can.edit || (can.operate && workflow.triggers.length > 0)) && <Divider />}
				{can.operate && workflow.triggers.length > 0 && (
					<MenuItem icon={workflow.paused ? "play" : "pause"} onClick={() => pause.mutate(workflow)}>
						{workflow.paused ? t("Voltar a rodar") : t("Parar")}
					</MenuItem>
				)}
				{can.edit && (
					<MenuItem icon="trash" danger onClick={() => files.ask({ what: "delete", workflow })}>
						{t("Apagar")}
					</MenuItem>
				)}
			</>
		);
	}
}

/** What waits to be published of a workflow. */
const WAITS: Record<NonNullable<WorkflowInfo["waits"]>, [Tone, string]> = {
	new: ["green", t("Novo, por publicar")],
	changed: ["data", t("Mudou, por publicar")],
	gone: ["red", t("Sai quando publicar")],
};

interface ItemProps {
	workflow: WorkflowInfo;
	news?: News;
	on: boolean;
	onMore: (element: Element) => void;
	onRename?: () => void;
	/** Being carried to a folder, or let go. */
	onCarry?: (going: boolean) => void;
}

function Item({ workflow, news, on, onMore, onRename, onCarry }: ItemProps) {
	const { name } = split(workflow.id);
	return (
		<div
			className={cx("sn", on && "on")}
			draggable={!!onCarry}
			onDragStart={(event) => {
				event.dataTransfer.effectAllowed = "move";
				onCarry?.(true);
			}}
			onDragEnd={() => onCarry?.(false)}
			onKeyDown={(event) => event.key === "F2" && onRename?.()}
		>
			<Glyph shape={lookOf(workflow.triggers[0]).shape} live={!workflow.paused && !workflow.draft} />
			<Link to="/w/$" params={{ _splat: workflow.id }} className="nm" title={name} aria-current={on ? "page" : undefined} draggable={false} style={workflow.draft ? { fontStyle: "italic" } : undefined}>
				{name}
			</Link>
			{workflow.draft && (
				<Mono color="t3" size={12}>
					{t("rascunho")}
				</Mono>
			)}
			{workflow.waits && (
				<span title={WAITS[workflow.waits][1]}>
					<Mark color={WAITS[workflow.waits][0]} size={7} />
				</span>
			)}
			{news && <NewsMark news={news} />}
			<SideButton icon="more" label={t("Mais de {name}", { name })} className="mo" onClick={(event) => onMore(event.currentTarget)} />
		</div>
	);
}
