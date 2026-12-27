import { useState } from "react";
import { type Column, Icon, Table } from "@/ds";
import { useNow } from "@/lib/clock";
import { t } from "@/lib/lang";
import { OpenRow } from "./OpenRow";
import { Value } from "./Value";
import type { Lines, Look, TableColumn, TableInfo } from "./api";
import { atRight, cellOf, cellText, kindOf, orderOf, ordered } from "./words";

/** Wide enough for what is in it, up to a point. */
function widthOf(column: TableColumn, { columns, rows }: Lines, now: number): number {
	const longest = rows.reduce((most, line) => {
		const text = cellOf(line, columns, column.name);
		const name = line.names[column.name];
		return Math.max(most, text ? cellText(column, text, now).length + (name ? name.length + 3 : 0) : 5);
	}, 0);
	return Math.min(280, Math.max(80, (column.name.length + 3) * 8, column.hidden ? 96 : longest * 8 + 8));
}

/** The rows of a table, each opening under itself. */
export function Grid({ table, lines, look, setLook }: { table: TableInfo; lines: Lines; look: Look; setLook: (next: Look) => void }) {
	const [open, setOpen] = useState<number | null>(null);
	const now = useNow(60_000);
	const order = orderOf(look, table.columns);
	const widths = table.columns.map((column) => widthOf(column, lines, now));
	const columns: Column[] = table.columns.map((column, index) => {
		const down = order?.column === column.name ? order.down : undefined;
		const by = { column: column.name, down: down === undefined ? column.kind === "number" || column.kind === "time" : !down };
		const head = (
			<>
				<span className="m tb-head">
					{column.name}
					{down !== undefined && (
						<span style={{ display: "flex", transform: down ? undefined : "rotate(180deg)" }}>
							<Icon name="down" size={13} />
						</span>
					)}
					{column.hidden && <Icon name="lock" size={12} />}
				</span>
				<span className="m">{column.pointsTo?.table ?? kindOf(column)}</span>
			</>
		);
		return {
			width: `minmax(${widths[index]}px, ${widths[index]}fr)`,
			align: atRight(column) ? "right" : "left",
			sort: down === undefined ? undefined : down ? "descending" : "ascending",
			name: ordered(column) ? (
				<button type="button" className="tb-col" onClick={() => setLook({ ...look, from: undefined, order: by })}>
					{head}
				</button>
			) : (
				<span className="tb-col">{head}</span>
			),
		};
	});
	return (
		<div className="tb-grid">
			<Table
				label={t("Linhas de {name}", { name: table.name })}
				columns={columns}
				minWidth={widths.reduce((sum, width) => sum + width + 20, 20)}
				rows={lines.rows.map((line, index) => ({
					key: String(index),
					selected: open === index,
					onPick: () => setOpen(open === index ? null : index),
					cells: table.columns.map((column) => <Value key={column.name} column={column} line={line} shown={lines.columns} now={now} />),
					below: open === index && <OpenRow table={table} line={line} shown={lines.columns} />,
				}))}
			/>
		</div>
	);
}
