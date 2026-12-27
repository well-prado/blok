import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Icon, Mark, Mono } from "@/ds";
import { t } from "@/lib/lang";
import type { Line, TableColumn } from "./api";
import { cellOf, cellText } from "./words";

export function Kept() {
	return (
		<span role="img" aria-label={t("Escondido")} title={t("Escondido")} className="tb-kept">
			<Icon name="lock" size={13} />
			<span />
		</span>
	);
}

/** The rows of `table` whose `column` is `value`. The value stays out of the address. */
export function ToRows({ table, column, value, className, children }: { table: string; column: string; value: string; className?: string; children: ReactNode }) {
	return (
		<Link to="/tables/$name" params={{ name: table }} state={{ look: { filters: [{ column, op: "is", value }] } }} className={className} onClick={(event) => event.stopPropagation()}>
			<Mark color="data" size={8} />
			{children}
		</Link>
	);
}

/** One value of a row. The app's data is text and nothing else. */
export function Value({ column, line, shown, now }: { column: TableColumn; line: Line; shown: string[]; now: number }) {
	if (column.hidden || line.hidden.includes(column.name)) return <Kept />;
	const text = cellOf(line, shown, column.name);
	if (text == null) return <Mono color="t3">{t("vazio")}</Mono>;
	const { pointsTo } = column;
	if (pointsTo && !line.cut.includes(column.name)) {
		return (
			<ToRows table={pointsTo.table} column={pointsTo.column} value={text} className="tb-to">
				<Mono color="t1">{text}</Mono>
				{line.names[column.name]}
			</ToRows>
		);
	}
	const said = cellText(column, text, now);
	return (
		<span title={said === text ? undefined : text}>
			<Mono color={column.kind === "time" || said !== text ? "t2" : "t1"}>
				{said}
				{line.cut.includes(column.name) && "…"}
			</Mono>
		</span>
	);
}
