import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { queries } from "@/api/hooks";
import { shapeOf } from "@/canvas/silhouette";
import { type Column, Icon, Mark, Mono, Panel, Silhouette, Status, Table } from "@/ds";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { usePhone } from "@/shell/phone";
import { Kept } from "./Value";
import type { TableColumn, TableInfo } from "./api";
import { kindOf } from "./words";

const COLUMNS: Column[] = [
	{ name: t("Coluna"), width: "minmax(130px, 1fr)" },
	{ name: t("Tipo"), width: "90px" },
	{ name: t("Aponta para"), width: "minmax(140px, 1fr)" },
	{ name: "", width: "110px" },
	{ name: t("Valores"), width: "120px" },
];

const ON_A_PHONE: Column[] = [
	{ name: t("Coluna"), width: "minmax(0, 1fr)" },
	{ name: t("Tipo"), width: "auto", align: "right" },
];

/** What a table is made of, whose values show, and the workflows that use it. */
export function Columns({ table }: { table: TableInfo }) {
	const workflows = useQuery(queries.workflows()).data ?? [];
	const uses = [...table.writes.map((id) => ({ id, does: t("grava") })), ...table.reads.map((id) => ({ id, does: t("lê") }))];
	const phone = usePhone();
	return (
		<div className="tb-two">
			<Panel title={t("Colunas")}>
				{phone ? <Table label={t("Colunas")} columns={ON_A_PHONE} rows={table.columns.map((column) => ({ key: column.name, cells: onPhone(column) }))} /> : <Wide table={table} />}
			</Panel>
			<Panel title={t("Quem usa")}>
				{uses.map(({ id, does }) => {
					const workflow = workflows.find((one) => one.id === id);
					return (
						<Link key={`${does} ${id}`} to="/w/$" params={{ _splat: id }} className="tr tb-use">
							<span style={{ color: "var(--t3)" }}>{does}</span>
							<span className="cut">{split(id).name}</span>
							{workflow && <Silhouette shape={shapeOf(workflow, undefined)} scale={0.7} />}
						</Link>
					);
				})}
				{!uses.length && <p className="tb-none">{t("Ninguém")}</p>}
			</Panel>
		</div>
	);
}

function onPhone(column: TableColumn): ReactNode[] {
	const name = <Mono color="t1">{column.name}</Mono>;
	if (column.hidden) return [name, <Kept key="kept" />];
	if (!column.pointsTo) return [name, <Mono key="kind">{kindOf(column)}</Mono>];
	return [name, <To key="to" table={column.pointsTo.table} />];
}

function To({ table }: { table: string }) {
	return (
		<Link to="/tables/$name" params={{ name: table }} className="b so tb-chip">
			<Mark color="data" size={8} />
			{table}
		</Link>
	);
}

function Wide({ table }: { table: TableInfo }) {
	return (
		<Table
			label={t("Colunas")}
			columns={COLUMNS}
			minWidth={700}
			rows={table.columns.map((column) => ({
				key: column.name,
				cells: [
					<Mono key="name" color="t1">
						{column.name}
					</Mono>,
					<Mono key="kind">{kindOf(column)}</Mono>,
					column.pointsTo && <To key="to" table={column.pointsTo.table} />,
					<span key="more" style={{ color: "var(--t3)" }}>
						{column.key ? t("chave") : column.nullable && t("pode ser vazio")}
					</span>,
					column.hidden ? (
						<span key="shows" className="status">
							<Icon name="lock" size={14} />
							{t("Escondida")}
						</span>
					) : (
						<Status key="shows" look="ok">
							{t("Aparecem")}
						</Status>
					),
				],
			}))}
		/>
	);
}
