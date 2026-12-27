import { type ReactNode, useState } from "react";
import { useNow } from "@/lib/clock";
import { OpenRow } from "./OpenRow";
import { Value } from "./Value";
import type { Lines, TableColumn, TableInfo } from "./api";
import { atRight, stamp } from "./words";

/** The few columns that tell a row apart on a phone: its key, its moment, whose it is, how much, and a word. */
export function facesOf(columns: TableColumn[]): (TableColumn | undefined)[] {
	const open = columns.filter((column) => !column.hidden);
	const key = open.find((column) => column.key) ?? open[0];
	const taken = new Set([key]);
	const first = (fits: (column: TableColumn) => boolean) => {
		const found = open.find((column) => !taken.has(column) && fits(column));
		if (found) taken.add(found);
		return found;
	};
	const time = first((column) => column.kind === "time" || !!stamp(column, "1700000000000", 0));
	const whose = first((column) => !!column.pointsTo) ?? first((column) => column.kind === "text");
	return [key, time, whose, first(atRight), first((column) => column.kind === "text" || column.kind === "bool")];
}

/** The rows on a phone. */
export function Cards({ table, lines, foot }: { table: TableInfo; lines: Lines; foot: ReactNode }) {
	const [open, setOpen] = useState<number | null>(null);
	const now = useNow(60_000);
	const [key, time, whose, much, word] = facesOf(table.columns);
	return (
		<>
			{lines.rows.map((line, index) => {
				const value = (column?: TableColumn) => column && <Value column={column.pointsTo && column === key ? { ...column, pointsTo: null } : column} line={line} shown={lines.columns} now={now} />;
				const turn = () => setOpen(open === index ? null : index);
				return (
					// biome-ignore lint/suspicious/noArrayIndexKey: a row is its place in the page
					<article key={index} className="gp tb-card">
						<button type="button" aria-expanded={open === index} onClick={turn}>
							{value(key)}
							{value(time)}
						</button>
						{(whose || much) && (
							<div>
								<span className="cut">{value(whose)}</span>
								{value(much)}
							</div>
						)}
						{word && <div className="cut">{value(word)}</div>}
						{open === index && <OpenRow table={table} line={line} shown={lines.columns} />}
					</article>
				);
			})}
			{foot}
		</>
	);
}
