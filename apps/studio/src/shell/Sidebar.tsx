import { useQuery } from "@tanstack/react-query";
import { Link, useRouterState } from "@tanstack/react-router";
import { type ReactNode, useMemo, useState, useSyncExternalStore } from "react";
import { queries, useAbout } from "@/api/hooks";
import type { WorkflowInfo } from "@/api/types";
import { Button, Divider, Empty, Icon, Logo, Mark, MenuItem, Mono, type Place, Popover, Search, Skeleton, below, cx } from "@/ds";
import { useBroken } from "@/connections/api";
import { useDoor } from "@/find/Doors";
import { MOD } from "@/find/Shortcuts";
import { title } from "@/lib/format";
import { type Folder, split, tree } from "@/lib/names";
import { useTheme } from "@/lib/looks";
import { useStored } from "@/lib/stored";
import { Notices } from "@/notices/Notices";
import { useNotices } from "@/notices/api";
import { useDead } from "@/queues/api";
import { type StartShape, lookOf } from "@/lib/triggers";
import { type News, newsOf } from "./news";
import { AREAS } from "./areas";
import { useSay } from "./Toasts";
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

const NEWS: Record<News, string> = { failed: "Falhou", stuck: "Presa", running: "Rodando" };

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

export function Sidebar() {
	const path = useRouterState({ select: (state) => state.location.pathname });
	const about = useAbout().data;
	const [small, setMin] = useStored<boolean>("sidebar-small", false);
	const min = useNarrow() || small;
	const [theme, setTheme] = useTheme();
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
		<aside className={cx("sd gp", min && "min")} aria-label="Barra lateral">
			<div className="sd-top">
				{min ? (
					<button type="button" className="sn" aria-label="Abrir a barra" onClick={() => setMin(false)}>
						<Logo width={34} />
					</button>
				) : (
					<>
						<Link to="/map" className="sd-app">
							<Logo width={34} />
							<span className="cut">{name}</span>
						</Link>
						<SideButton icon="side" label="Recolher a barra" onClick={() => setMin(true)} />
					</>
				)}
			</div>
			<div className="sd-find">
				<button type="button" className="sn" aria-label="Buscar" title={min ? "Buscar" : undefined} onClick={() => door("find")}>
					<Icon name="search" />
					{!min && (
						<>
							<span className="nm">Buscar</span>
							<Mono color="t3" size={12}>
								{MOD} K
							</Mono>
						</>
					)}
				</button>
			</div>
			<nav aria-label="App" className="sd-nav">
				{AREAS.map((area) => {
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
			<div className="ft">
				<Link to="/settings" className={cx("sb", path.startsWith("/settings") && "on")} aria-label="Ajustes" title="Ajustes">
					<Icon name="gear" size={17} />
				</Link>
				<span className="ft-news">
					<SideButton
						icon="bell"
						label={unread ? `Avisos, ${unread} sem ler` : "Avisos"}
						onClick={(event) => setNotices(min ? { left: 72, bottom: 12 } : { left: event.currentTarget.getBoundingClientRect().left - 44, bottom: 64 })}
					/>
					{unread > 0 && <Mark color="red" size={7} />}
				</span>
				<SideButton icon="sun" label={theme === "dark" ? "Usar o tema claro" : "Usar o tema escuro"} onClick={() => setTheme(theme === "dark" ? "light" : "dark")} />
				<SideButton icon="user" label="Sua conta" onClick={(event) => setAccount({ left: event.currentTarget.getBoundingClientRect().left, bottom: 64 })} />
			</div>
			{notices && <Notices at={notices} onClose={() => setNotices(null)} />}
			{account && (
				<Popover label="Sua conta" at={account} width={220} onClose={() => setAccount(null)}>
					<div style={{ padding: "8px 10px", fontSize: 13, lineHeight: "18px", color: "var(--t3)" }}>
						{about?.can?.edit ? "Pode editar" : about?.can?.operate ? "Pode operar" : "Só vê"}
						<br />
						BLOK {about?.blok}
					</div>
					{about?.signIn && (
						<>
							<Divider />
							<MenuItem icon="out" onClick={signOut}>
								Sair
							</MenuItem>
						</>
					)}
				</Popover>
			)}
		</aside>
	);
}

const NARROW = matchMedia("(max-width: 760px)");
const hearNarrow = (tell: () => void) => {
	NARROW.addEventListener("change", tell);
	return () => NARROW.removeEventListener("change", tell);
};
/** A window with no room for the whole bar. */
const useNarrow = () => useSyncExternalStore(hearNarrow, () => NARROW.matches);

function SideButton(p: { icon: Parameters<typeof Icon>[0]["name"]; label: string; className?: string; onClick: (event: React.MouseEvent<HTMLButtonElement>) => void }) {
	return (
		<button type="button" className={cx("sb", p.className)} aria-label={p.label} title={p.label} onClick={p.onClick}>
			<Icon name={p.icon} size={17} />
		</button>
	);
}

function Section({ name, children }: { name: string; children: ReactNode }) {
	return (
		<>
			<div className="sl">
				<span>{name}</span>
			</div>
			{children}
		</>
	);
}

function Workflows({ path }: { path: string }) {
	const { data, isError, isPending, refetch } = useQuery(queries.workflows());
	const recent = useQuery(queries.runs({ limit: 100 })).data?.runs;
	const stuck = useQuery(queries.runs({ status: "stuck", limit: 100 }, 15_000)).data?.runs;
	const news = useMemo(() => newsOf(recent ?? [], stuck ?? []), [recent, stuck]);
	const [open, setOpen] = useStored<string[]>("folders", []);
	const [stars, setStars] = useStored<string[]>("stars", []);
	const [words, setWords] = useState("");
	const [menu, setMenu] = useState<{ at: Place; workflow: WorkflowInfo } | null>(null);
	const say = useSay();

	const all = data ?? [];
	const chosen = path.startsWith("/w/") ? decodeURIComponent(path.slice(3)) : undefined;
	const found = words ? all.filter((one) => one.id.toLowerCase().includes(words.toLowerCase())) : all;
	const root = useMemo(() => tree(found), [found]);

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
						title={isError ? "A lista não carregou" : "Nenhum workflow"}
						action={isError && <Button variant="secondary" compact icon="refresh" onClick={() => refetch()}>Tentar de novo</Button>}
					/>
				</Section>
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
					<div key={inside.path}>
						<button
							type="button"
							className="sn"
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
						{shown && <div className="sf">{list(inside)}</div>}
					</div>
				);
			})}
		</>
	);
	const starred = all.filter((one) => stars.includes(one.id));
	return (
		<div className="sd-list scr">
			{starred.length > 0 && (
				<Section name="Favoritos">
					<div className="fl">{starred.map(item)}</div>
				</Section>
			)}
			<Section name="Workflows">
				{all.length > MANY && (
					<div style={{ padding: "0 0 6px" }}>
						<Search value={words} onChange={setWords} placeholder="Buscar workflow" width="100%" />
					</div>
				)}
				{list(root)}
				{!found.length && <div className="sn">Nada com esse nome</div>}
			</Section>
			{menu && (
				<Popover label={`Mais de ${split(menu.workflow.id).name}`} at={menu.at} width={220} onClose={() => setMenu(null)}>
					<MenuItem
						icon="star"
						onClick={() => {
							const { id } = menu.workflow;
							setStars(stars.includes(id) ? stars.filter((one) => one !== id) : [...stars, id]);
							setMenu(null);
						}}
					>
						{stars.includes(menu.workflow.id) ? "Tirar dos favoritos" : "Favoritar"}
					</MenuItem>
					{menu.workflow.file && (
						<MenuItem
							icon="copy"
							onClick={() => {
								navigator.clipboard.writeText(menu.workflow.file ?? "").then(
									() => say({ text: "Caminho copiado" }),
									() => say({ text: "O navegador não deixou copiar", color: "red" }),
								);
								setMenu(null);
							}}
						>
							Copiar o caminho
						</MenuItem>
					)}
				</Popover>
			)}
		</div>
	);
}

function Item({ workflow, news, on, onMore }: { workflow: WorkflowInfo; news?: News; on: boolean; onMore: (element: Element) => void }) {
	const { name } = split(workflow.id);
	return (
		<div className={cx("sn", on && "on")}>
			<Glyph shape={lookOf(workflow.triggers[0]).shape} live={!workflow.paused} />
			<Link to="/w/$" params={{ _splat: workflow.id }} className="nm" title={name} aria-current={on ? "page" : undefined}>
				{name}
			</Link>
			{news && <NewsMark news={news} />}
			<SideButton icon="more" label={`Mais de ${name}`} className="mo" onClick={(event) => onMore(event.currentTarget)} />
		</div>
	);
}
