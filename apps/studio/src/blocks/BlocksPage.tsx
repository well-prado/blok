import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useDeferredValue, useMemo } from "react";
import { useAbout, useCan } from "@/api/hooks";
import { type NodeKind, failing, nodeQueries } from "@/api/nodes";
import type { NodeRow } from "@/api/types";
import { iconFor, iconOf } from "@/canvas/graph";
import { Button, Cap, CapGrid, Chip, Empty, Mono, Search, Skeleton, Tabs } from "@/ds";
import { count } from "@/lib/format";
import { t } from "@/lib/lang";
import { Header, Page, Trouble } from "@/shell/Page";
import { Command } from "@/shell/copy";
import { BringPack } from "@/plans/Bring";
import { nodeName } from "./names";
import { connectorName, connectors, find } from "./words";

export type Shelf = "app" | "builtin" | "catalog";

export interface BlocksSearch {
	from?: Exclude<Shelf, "app">;
	q?: string;
	/** The connector whose blocks are shown. */
	of?: string;
}

const TABS: { value: Shelf; text: string }[] = [
	{ value: "app", text: t("Do app") },
	{ value: "builtin", text: t("Prontos") },
	{ value: "catalog", text: t("Catálogo") },
];

/** Where blocks come from, and the ready workflows made with them. */
export function ShelfTabs({ at, q }: { at: Shelf | "templates"; q?: string }) {
	const go = useNavigate();
	const about = useAbout().data;
	const tabs = [...TABS, { value: "templates" as const, text: t("Modelos") }];
	return (
		<Tabs
			label={t("De onde")}
			items={about?.ticketsFrom ? tabs.slice(0, 2) : tabs}
			value={at}
			onChange={(value) => {
				const words = q || undefined;
				if (value === "templates") go({ to: "/blocks/templates", search: { q: words }, replace: true });
				else go({ to: "/blocks", search: { from: value === "app" ? undefined : value, q: words }, replace: true });
			}}
		/>
	);
}

const KINDS: Record<Shelf, NodeKind[]> = { app: ["project"], builtin: ["builtin"], catalog: ["block", "catalog"] };

export function readBlocksSearch(raw: Record<string, unknown>): BlocksSearch {
	const text = (value: unknown) => (typeof value === "string" && value ? value : undefined);
	const from = raw.from === "builtin" || raw.from === "catalog" ? raw.from : undefined;
	return { from, q: text(raw.q), of: from === "catalog" ? text(raw.of) : undefined };
}

export function BlocksPage({ search }: { search: BlocksSearch }) {
	const go = useNavigate();
	const at = search.from ?? "app";
	const shelf = useQuery(nodeQueries.shelf(KINDS[at]));
	const change = (next: BlocksSearch) => go({ to: "/blocks", search: next, replace: true });
	const can = useCan();
	const words = search.q ?? "";
	const waiting = shelf.isPending || (at === "catalog" && shelf.data?.catalog === "loading");
	return (
		<Page label={t("Blocos")}>
			<Header title={t("Blocos")} />
			<div className="page-body scr">
				<div className="bar">
					<ShelfTabs at={at} q={search.q} />
					{search.of && <Chip onRemove={() => change({ ...search, of: undefined })}>{connectorName(search.of)}</Chip>}
					<span style={{ flex: 1 }} />
					<Search value={words} onChange={(q) => change({ ...search, q: q || undefined })} placeholder={t("Buscar bloco")} />
					{search.of && <BringPack key={search.of} name={search.of} onDone={() => change({})} />}
					{at === "app" && can.build && (
						<Button variant="primary" icon="plus" onClick={() => go({ to: "/blocks/new" })}>
							{t("Novo bloco")}
						</Button>
					)}
				</div>
				{shelf.isError && !shelf.data ? (
					<Trouble error={shelf.error} retry={shelf.refetch} />
				) : waiting ? (
					<Loading />
				) : at === "catalog" && shelf.data?.catalog !== "ready" && !shelf.data?.nodes.length ? (
					<NoCatalog off={shelf.data?.catalog === "off"} retry={shelf.refetch} />
				) : (
					<Found at={at} nodes={shelf.data?.nodes ?? []} search={search} />
				)}
			</div>
		</Page>
	);
}

function Found({ at, nodes, search }: { at: Shelf; nodes: NodeRow[]; search: BlocksSearch }) {
	const words = useDeferredValue(search.q ?? "");
	const can = useCan();
	const tests = useQuery(nodeQueries.tests(at === "app" && !!can.test)).data;
	const broken = useMemo(() => new Set(tests?.files.filter((file) => failing(file.last)).map((file) => file.id)), [tests]);
	const found = useMemo(() => find(search.of ? nodes.filter((node) => node.source.name === search.of) : nodes, words), [nodes, search.of, words]);
	const groups = useMemo(() => (at === "catalog" && !search.of ? connectors(found) : []), [at, search.of, found]);

	if (!found.length) {
		return (
			<div className="page-mid">
				{words ? <Empty shape="bbb" title={t("Nada com “{words}”", { words })} action={at !== "catalog" ? <InCatalog words={words} /> : can.build && <WriteIt />} /> : <Empty shape="bbb" title={t("Nenhum bloco seu ainda")} />}
			</div>
		);
	}
	if (groups.length) {
		return (
			<CapGrid>
				{groups.map((one) => (
					<Cap
						key={one.name}
						icon={iconOf(`${one.name}/`)}
						name={one.title}
						sub={one.nodes.length === 1 ? t("1 bloco") : t("{count} blocos", { count: count(one.nodes.length) })}
						port="port"
						link={{ to: "/blocks", search: { from: "catalog", of: one.name, q: search.q } }}
					/>
				))}
			</CapGrid>
		);
	}
	return (
		<CapGrid>
			{found.map((node) => {
				const bad = broken.has(node.id);
				const mine = at === "app";
				return (
					<Cap
						key={node.id}
						icon={iconFor(node)}
						name={nodeName(node)}
						sub={node.id}
						about={node.description}
						port={bad ? "red" : node.add || (mine && !node.uses) ? "port" : "green"}
						right={bad ? <Mono color="rtxt" size={12}>{t("teste falha")}</Mono> : node.uses ? <Mono color="t3" size={12}>{count(node.uses)}</Mono> : mine ? <Mono color="t3" size={12}>{t("sem uso")}</Mono> : undefined}
						link={{ to: "/blocks/node/$", params: { _splat: node.id } }}
					/>
				);
			})}
		</CapGrid>
	);
}

function WriteIt() {
	const go = useNavigate();
	return (
		<Button variant="primary" icon="plus" onClick={() => go({ to: "/blocks/new" })}>
			{t("Escrever esse bloco")}
		</Button>
	);
}

function InCatalog({ words }: { words: string }) {
	const go = useNavigate();
	return (
		<Button variant="secondary" icon="search" onClick={() => go({ to: "/blocks", search: { from: "catalog", q: words } })}>
			{t("Buscar no catálogo")}
		</Button>
	);
}

export function NoCatalog({ off, retry }: { off: boolean; retry: () => void }) {
	return (
		<div className="page-mid">
			{off ? (
				<Empty shape="bbb" title={t("O catálogo abre onde o app é escrito")} action={<Command line="blokctl dev" />} />
			) : (
				<Empty
					shape="bbb"
					state="fail"
					at={1}
					title={t("O catálogo não respondeu")}
					action={
						<Button variant="secondary" icon="refresh" onClick={retry}>
							{t("Tentar de novo")}
						</Button>
					}
				/>
			)}
		</div>
	);
}

function Loading() {
	return (
		<CapGrid label={t("Lendo")}>
			{Array.from({ length: 12 }, (_, index) => (
				// biome-ignore lint/suspicious/noArrayIndexKey: shapes with no name of their own
				<div key={index} className="gp" style={{ height: 64, borderRadius: 13, boxSizing: "border-box", padding: 12, display: "flex", alignItems: "center", gap: 12 }}>
					<Skeleton width={32} height={32} radius={9} />
					<span style={{ display: "flex", flexDirection: "column", gap: 8 }}>
						<Skeleton width={90 + ((index * 37) % 60)} />
						<Skeleton width={120} height={8} />
					</span>
				</div>
			))}
		</CapGrid>
	);
}
