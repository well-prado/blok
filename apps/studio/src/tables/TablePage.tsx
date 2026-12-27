import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useRef, useState } from "react";
import { ApiError } from "@/api/client";
import { useCan } from "@/api/hooks";
import { Button, Chip, Empty, Icon, Panel, type Place, Skeleton, Tabs, below } from "@/ds";
import { t } from "@/lib/lang";
import { Header, Page, Trouble } from "@/shell/Page";
import { useSignOut } from "@/shell/SignIn";
import { usePhone } from "@/shell/phone";
import { Cards } from "./Cards";
import { Columns } from "./Columns";
import { FilterBox } from "./FilterBox";
import { Grid } from "./Grid";
import { type Filter, type Look, type TableInfo, tableQueries } from "./api";
import { useLook } from "./look";
import "./tables.css";
import { filterText, pageText } from "./words";

const PAGE = 50;

/** One table: its rows as they are, or what its columns are and who uses it. */
export function TablePage({ name, columns: at }: { name: string; columns: boolean }) {
	const table = useQuery(tableQueries.one(name));
	const opens = !!useCan().seeTables;
	const go = useNavigate();
	const [look, setLook] = useLook(name);
	const [box, setBox] = useState<{ at: Place; column?: string } | null>(null);
	const phone = usePhone();
	const cache = useQueryClient();
	const button = useRef<HTMLSpanElement>(null);
	const columns = table.data?.columns ?? [];
	const filters = look.filters ?? [];
	const change = (next: "rows" | "columns") => go({ to: "/tables/$name", params: { name }, search: { columns: next === "columns" || undefined }, state: { look }, replace: true });
	const openFilter = (column?: string) => button.current && setBox({ at: below(button.current, 340, "right"), column });
	const busy = !at && opens && !!table.data;
	return (
		<Page label={t("Tabela {name}", { name })}>
			<Header path={[{ text: t("Tabelas"), link: { to: "/tables" } }]} title={name} />
			<div className="page-body scr">
				<div className="bar">
					<Tabs
						label={t("Parte")}
						items={[
							{ value: "rows", text: t("Linhas") },
							{ value: "columns", text: t("Colunas") },
						]}
						value={at ? "columns" : "rows"}
						onChange={change}
					/>
					{busy &&
						filters.map((filter, index) => (
							// biome-ignore lint/suspicious/noArrayIndexKey: two filters may say the same
							<Chip key={index} onRemove={() => setLook({ ...look, from: undefined, filters: filters.filter((_, place) => place !== index) })}>
								{filterText(
									filter,
									columns.find((column) => column.name === filter.column),
								)}
							</Chip>
						))}
					{busy && !phone && (
						<>
							<span style={{ flex: 1 }} />
							<span ref={button}>
								<Button variant="secondary" icon="filter" selected={!!box} onClick={() => openFilter()}>
									{t("Filtrar")}
								</Button>
							</span>
							<Button variant="secondary" icon="refresh" label={t("Ler de novo")} onClick={() => cache.invalidateQueries({ queryKey: ["table-lines", name] })} />
						</>
					)}
				</div>
				{table.isError && !table.data ? (
					<Trouble error={table.error} retry={table.refetch} />
				) : !table.data ? (
					<Reading />
				) : at ? (
					<Columns table={table.data} />
				) : opens ? (
					<Lines table={table.data} look={look} setLook={setLook} phone={phone} onFilter={openFilter} onUsers={() => change("columns")} />
				) : (
					<Closed onColumns={() => change("columns")} />
				)}
			</div>
			{box && (
				<FilterBox
					at={box.at}
					columns={columns}
					column={box.column}
					onClose={() => setBox(null)}
					onAdd={(filter: Filter) => {
						setBox(null);
						setLook({ ...look, from: undefined, filters: [...filters, filter] });
					}}
				/>
			)}
		</Page>
	);
}

/** The rows, or why there is none to show. */
function Lines({ table, look, setLook, phone, onFilter, onUsers }: { table: TableInfo; look: Look; setLook: (next: Look) => void; phone: boolean; onFilter: (column?: string) => void; onUsers: () => void }) {
	const lines = useQuery(tableQueries.lines(table.name, look, true));
	const filtered = !!look.filters?.length;
	const code = lines.error instanceof ApiError ? lines.error.code : "";
	const key = table.columns.find((column) => column.key && !column.hidden);
	const clear = filtered && (
		<Button variant="secondary" icon="x" onClick={() => setLook({ order: look.order })}>
			{t("Tirar o filtro")}
		</Button>
	);
	if (code === "table_too_slow" || code === "table_bad_value") {
		return (
			<div className="page-mid">
				<Empty
					shape="bbb"
					state="fail"
					at={1}
					title={code === "table_too_slow" ? t("A busca passou de 2 segundos e parou") : t("A coluna não guarda esse valor")}
					action={
						<div className="tb-ways">
							{key && !phone && (
								<Button variant="secondary" icon="search" onClick={() => onFilter(key.name)}>
									{t("Procurar pelo {name}", { name: key.name })}
								</Button>
							)}
							{clear}
						</div>
					}
				/>
			</div>
		);
	}
	if (lines.isError) return <Trouble error={lines.error} retry={lines.refetch} />;
	if (!lines.data) return <Reading />;
	const { rows, from, more } = lines.data;
	if (!rows.length && !from) {
		return (
			<div className="page-mid">
				{filtered ? (
					<Empty shape="bbb" title={t("Nenhuma linha")} action={clear} />
				) : (
					<Empty
						shape="b"
						title={t("Nenhuma linha ainda")}
						action={
							table.writes.length > 0 && (
								<Button variant="secondary" icon="flow" onClick={onUsers}>
									{t("Ver quem grava")}
								</Button>
							)
						}
					/>
				)}
			</div>
		);
	}
	const turn = (to: number) => setLook({ ...look, from: to || undefined });
	const foot = (
		<div className="tb-foot">
			<span className="m">{rows.length ? pageText(lines.data) : t("Acabaram as linhas")}</span>
			{(from > 0 || more) && (
				<span>
					<Button icon="left" label={t("Página anterior")} disabled={!from || lines.isFetching} onClick={() => turn(Math.max(0, from - PAGE))} />
					<Button icon="right" label={t("Próxima página")} disabled={!more || lines.isFetching} onClick={() => turn(from + PAGE)} />
				</span>
			)}
		</div>
	);
	// An open row is of the page it was opened in.
	const at = `${lines.dataUpdatedAt} ${from}`;
	return phone ? (
		<Cards key={at} table={table} lines={lines.data} foot={foot} />
	) : (
		<Panel>
			<Grid key={at} table={table} lines={lines.data} look={look} setLook={setLook} />
			{foot}
		</Panel>
	);
}

/** A key that sees the app and not its customers. */
function Closed({ onColumns }: { onColumns: () => void }) {
	const out = useSignOut();
	return (
		<div className="page-mid">
			<div className="empty-box">
				<span style={{ color: "var(--t3)", display: "flex" }}>
					<Icon name="lock" size={44} />
				</span>
				<p>{t("Sua chave não abre as linhas")}</p>
				<div className="tb-ways">
					<Button variant="secondary" icon="grid" onClick={onColumns}>
						{t("Ver as colunas")}
					</Button>
					<Button onClick={out}>{t("Trocar de chave")}</Button>
				</div>
			</div>
		</div>
	);
}

function Reading() {
	return (
		<Panel>
			<div role="status" aria-label={t("Lendo")}>
				{Array.from({ length: 9 }, (_, line) => (
					<div key={`line ${line}`} className={line ? "tr tb-reading" : "tr th tb-reading"}>
						{[44, 120, 70, 60, 110].map((width) => (
							<Skeleton key={width} width={line ? width : width / 2} />
						))}
					</div>
				))}
			</div>
		</Panel>
	);
}
