import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useMemo } from "react";
import { ApiError } from "@/api/client";
import { queries } from "@/api/hooks";
import type { WorkflowInfo } from "@/api/types";
import { shapeOf } from "@/canvas/silhouette";
import { type Column, Empty, Mono, Panel, Search, Silhouette, Skeleton, Table, Tile } from "@/ds";
import { plain } from "@/find/rows";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { Header, Page, Trouble } from "@/shell/Page";
import { usePhone } from "@/shell/phone";
import { type TableRow, tableQueries } from "./api";
import "./tables.css";
import { groupsOf, rowsText } from "./words";

const COLUMNS: Column[] = [
	{ name: t("Tabela"), width: "minmax(170px, 1fr)" },
	{ name: t("Linhas"), width: "110px", align: "right" },
	{ name: t("Quem grava"), width: "minmax(0, 1.5fr)" },
	{ name: t("Quem lê"), width: "minmax(0, 1.5fr)" },
];
const ON_A_PHONE: Column[] = [
	{ name: t("Tabela"), width: "minmax(0, 1fr)" },
	{ name: t("Linhas"), width: "auto", align: "right" },
];

/** Every table of the app, and which workflows write and read it. */
export function TablesPage({ words }: { words: string }) {
	const go = useNavigate();
	const list = useQuery(tableQueries.list());
	const phone = usePhone();
	const typed = plain(words);
	const groups = groupsOf((list.data ?? []).filter((table) => plain(table.name).includes(typed)));
	// The Studio of a panel shows many projects and opens the tables of none.
	const shut = list.error instanceof ApiError && list.error.code === "no_tables";
	return (
		<Page label={t("Tabelas")}>
			<Header title={t("Tabelas")} />
			<div className="page-body scr">
				{shut ? (
					<div className="page-mid">
						<Empty shape="bb" title={t("As tabelas não abrem neste Studio")} />
					</div>
				) : list.isError && !list.data ? (
					<Trouble error={list.error} retry={list.refetch} />
				) : list.isPending ? (
					<Skeleton width="100%" height={320} radius={20} />
				) : !list.data.length ? (
					<div className="page-mid">
						<Empty shape="bb" title={t("Nenhuma tabela")} />
					</div>
				) : (
					<>
						{!phone && (
							<div className="bar">
								<Search value={words} onChange={(q) => go({ to: "/tables", search: { q: q || undefined }, replace: true })} placeholder={t("Buscar tabela")} />
							</div>
						)}
						{groups.map((group) => (
							<Panel key={group.title} title={group.title}>
								<Group title={group.title} tables={group.tables} phone={phone} />
							</Panel>
						))}
						{!groups.length && (
							<div className="page-mid">
								<Empty shape="bb" title={t("Nada com “{words}”", { words })} />
							</div>
						)}
					</>
				)}
			</div>
		</Page>
	);
}

function Group({ title, tables, phone }: { title: string; tables: TableRow[]; phone: boolean }) {
	const workflows = useQuery(queries.workflows()).data;
	const known = useMemo(() => new Map((workflows ?? []).map((one) => [one.id, one])), [workflows]);
	const rows = tables.map((table) => {
		const name = <span style={{ fontWeight: 500 }}>{table.name}</span>;
		const count = (
			<Mono key="rows" color={phone ? "t3" : "t2"}>
				{rowsText(table.rows)}
			</Mono>
		);
		return {
			key: table.name,
			link: { to: "/tables/$name", params: { name: table.name } } as const,
			cells: phone
				? [name, count]
				: [
						<span key="name" className="tb-name">
							<Tile icon="grid" size={28} />
							{name}
						</span>,
						count,
						<Users key="writes" ids={table.writes} known={known} />,
						<Users key="reads" ids={table.reads} known={known} />,
					],
		};
	});
	return (
		<div className={phone ? "tb-phone" : undefined}>
			<Table label={title} columns={phone ? ON_A_PHONE : COLUMNS} rows={rows} minWidth={phone ? undefined : 720} />
		</div>
	);
}

function Users({ ids, known }: { ids: string[]; known: Map<string, WorkflowInfo> }) {
	const there = ids.flatMap((id) => known.get(id) ?? []);
	if (!there.length) return <span style={{ color: "var(--t3)" }}>{t("ninguém")}</span>;
	return (
		<span className="tb-users">
			{there.map((workflow) => {
				const { name } = split(workflow.id);
				return (
					<span key={workflow.id} title={name}>
						<Silhouette shape={shapeOf(workflow, undefined)} scale={0.6} label={name} />
					</span>
				);
			})}
		</span>
	);
}
