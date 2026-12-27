import { count } from "@/lib/format";
import { LOCALE, t } from "@/lib/lang";
import type { Filter, Key, Line, Lines, Look, Op, Rows, TableColumn, TableRow } from "./api";

const KIND: Partial<Record<TableColumn["kind"], string>> = { text: t("texto"), bool: t("sim ou não"), time: t("data|day"), json: "json", bytes: t("arquivo") };

/** What a column holds, in a word. */
export function kindOf({ kind, type }: Pick<TableColumn, "kind" | "type">): string {
	if (kind === "number") return /int|serial/i.test(type) ? t("inteiro") : t("número");
	return KIND[kind] ?? type.toLowerCase();
}

export const OPS: Record<Op, string> = { is: t("é"), isNot: t("não é"), contains: t("contém"), over: t("maior que"), under: t("menor que"), empty: t("está vazio"), filled: t("tem valor") };

export const valued = (op: Op) => op !== "empty" && op !== "filled";

/** What can be asked of a column. */
export function opsFor(column: TableColumn): Op[] {
	const blank: Op[] = column.nullable ? ["empty", "filled"] : [];
	switch (column.kind) {
		case "json":
		case "bytes":
			return ["empty", "filled"];
		case "bool":
			return ["is", ...blank];
		case "number":
		case "time":
			return ["is", "isNot", "over", "under", ...blank];
		default:
			return ["is", "isNot", "contains", ...blank];
	}
}

export const ordered = (column: TableColumn) => !column.hidden && !["json", "bytes", "other"].includes(column.kind);

const yes = (text: string) => ["true", "t", "1"].includes(text.toLowerCase());

export function filterText({ column, op, value }: Filter, of?: TableColumn): string {
	const said = of?.kind === "bool" ? (yes(value) ? t("sim") : t("não")) : value;
	return `${column} ${OPS[op]}${valued(op) ? ` ${said}` : ""}`;
}

/** `48.210`; `≈` is the database's guess, `+` is where the counting stopped. */
export const rowsText = (rows: Rows | null) => (rows ? `${rows.sure === "guess" ? "≈ " : ""}${count(rows.count)}${rows.sure === "atLeast" ? "+" : ""}` : "");

/** `1 a 50 de 48.210`, or `5 linhas` when they are all here. */
export function pageText({ from, rows, more, total }: Lines): string {
	if (!from && !more) return rows.length === 1 ? t("1 linha") : t("{count} linhas", { count: count(rows.length) });
	const sure = { exact: t("de"), guess: t("de cerca de"), atLeast: t("de mais de") };
	const of = total ? ` ${sure[total.sure]} ${count(total.count)}` : "";
	return t("{count} a {count2}{of}", { count: count(from + 1), count2: count(from + rows.length), of });
}

const DAY = new Intl.DateTimeFormat(LOCALE, { day: "numeric", month: "short" });
const YEAR = new Intl.DateTimeFormat(LOCALE, { day: "numeric", month: "short", year: "numeric" });
const short = (text: string) => text.replaceAll(" de ", " ").replace(".", "");
const two = (value: number) => String(value).padStart(2, "0");

const WRITTEN = /^(\d{4})-(\d\d)-(\d\d)(?:[ T](\d\d):(\d\d)(?::(\d\d)(?:\.\d+)?)?)?\s*(Z|[+-]\d\d(?::?\d\d)?)?$/;

const calendar = (date: Date, today: Date) => short((date.getFullYear() === today.getFullYear() ? DAY : YEAR).format(date));

function day(date: Date, today: Date): string {
	const apart = Math.round((new Date(today.getFullYear(), today.getMonth(), today.getDate()).getTime() - new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime()) / 86_400_000);
	if (apart === 0) return t("hoje");
	if (apart === 1) return t("ontem");
	return calendar(date, today);
}

const clock = (date: Date) => `${two(date.getHours())}:${two(date.getMinutes())}:${two(date.getSeconds())}`;

/**
 * A date as people read it: `hoje, 10:30:12`. One that says its zone is told in this person's; one
 * that does not keeps what is written, and is never called today: nobody knows whose hour it is.
 */
export function dateText(text: string, now: number): string {
	const [, year, month, date, hour, minute, second = "0", zone] = WRITTEN.exec(text) ?? [];
	if (!year) return text;
	const today = new Date(now);
	const written = new Date(Number(year), Number(month) - 1, Number(date), Number(hour ?? 0), Number(minute ?? 0), Number(second));
	if (!hour) return day(written, today);
	if (!zone) return t("{value}, {time}", { value: calendar(written, today), time: clock(written) });
	const offset = zone === "Z" ? 0 : Number(`${zone[0]}1`) * (Number(zone.slice(1, 3)) * 60 + Number(zone.replace(":", "").slice(3) || 0));
	const at = new Date(Date.UTC(Number(year), Number(month) - 1, Number(date), Number(hour), Number(minute) - offset, Number(second)));
	return `${day(at, today)}, ${clock(at)}`;
}

/** The moment a whole number stands for, in a column named as one: `paid_at`, `created_ms`. */
export function stamp(column: Pick<TableColumn, "name" | "kind">, text: string, now: number): string | undefined {
	if (column.kind !== "number" || !/(_at|_ms|_until|At|Ms)$/.test(column.name)) return;
	const ms = /^\d{13}$/.test(text) ? Number(text) : /^\d{10}$/.test(text) && !/_?ms$/i.test(column.name) ? Number(text) * 1000 : Number.NaN;
	if (Number.isNaN(ms)) return;
	const at = new Date(ms);
	return `${day(at, new Date(now))}, ${clock(at)}`;
}

/** A value in the list. */
export function cellText(column: TableColumn, text: string, now: number): string {
	if (column.kind === "time") return dateText(text, now);
	if (column.kind === "bool") return yes(text) ? t("sim") : t("não");
	return stamp(column, text, now) ?? text;
}

/** Numbers stand at the right, except what is an id or a moment. */
export const atRight = (column: TableColumn) => column.kind === "number" && !column.key && !column.pointsTo && !/(_at|_ms|_until|At|Ms)$/.test(column.name);

export function cellOf(line: Pick<Line, "cells">, columns: string[], name: string): string | null {
	return line.cells[columns.indexOf(name)] ?? null;
}

/** What names a row: its whole primary key. Null when there is none, or a part of it is kept back. */
export function keyOf(line: Line, shown: string[], columns: TableColumn[]): Key | null {
	const keys = columns.filter((column) => column.key);
	const key: Key = {};
	for (const { name, kind } of keys) {
		const value = cellOf(line, shown, name);
		if (value == null || kind === "json" || kind === "bytes" || line.cut.includes(name) || line.hidden.includes(name)) return null;
		key[name] = value;
	}
	return keys.length ? key : null;
}

/** The row as JSON, to paste somewhere: numbers and JSON as themselves. */
export function asJson(line: Line, shown: string[], columns: TableColumn[]): string {
	const value = (column: TableColumn, text: string | null): unknown => {
		if (text == null) return null;
		if (column.kind === "bool") return yes(text);
		if (column.kind === "number") return String(Number(text)) === text ? Number(text) : text;
		if (column.kind !== "json") return text;
		try {
			return JSON.parse(text);
		} catch {
			return text;
		}
	};
	const open = columns.filter((column) => shown.includes(column.name) && !line.hidden.includes(column.name));
	return JSON.stringify(Object.fromEntries(open.map((column) => [column.name, value(column, cellOf(line, shown, column.name))])), null, 2);
}

/** The app's own tables first, then those of each block. */
export function groupsOf(tables: TableRow[]): { title: string; tables: TableRow[] }[] {
	const blocks = [...new Set(tables.flatMap((table) => table.block ?? []))].sort();
	return [
		{ title: t("Do app"), tables: tables.filter((table) => !table.block) },
		...blocks.map((block) => ({ title: t("Do bloco {block}", { block: block.replace(/^@blok\//, "") }), tables: tables.filter((table) => table.block === block) })),
	].filter((group) => group.tables.length);
}

/** The order rows come in: the one asked for, else the newest key first. */
export const orderOf = (look: Look, columns: TableColumn[]) => {
	const key = columns.find((column) => column.key && !column.hidden);
	return look.order ?? (key && { column: key.name, down: true });
};
