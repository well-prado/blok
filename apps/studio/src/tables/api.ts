import { keepPreviousData, queryOptions } from "@tanstack/react-query";
import { v1 } from "@/api/client";

export interface Rows {
	count: number;
	/** `guess` is the database's own; `atLeast` stopped counting there. */
	sure: "exact" | "guess" | "atLeast";
}

export interface TableRow {
	name: string;
	/** The block whose migration makes it, as `@blok/auth`. */
	block: string | null;
	rows: Rows | null;
	/** Ids of workflows. */
	writes: string[];
	reads: string[];
}

export interface TableColumn {
	name: string;
	/** As the migration declares it. */
	type: string;
	kind: "text" | "number" | "bool" | "time" | "json" | "bytes" | "other";
	nullable: boolean;
	key: boolean;
	pointsTo: { table: string; column: string } | null;
	/** Nobody sees its values: a password, a token. */
	hidden: boolean;
}

export interface TableInfo extends TableRow {
	columns: TableColumn[];
}

export type Op = "is" | "isNot" | "contains" | "over" | "under" | "empty" | "filled";

export interface Filter {
	column: string;
	op: Op;
	value: string;
}

/** What is asked of a table. It goes in the history and never in the address: a filter may hold a customer's e-mail. */
export interface Look {
	filters?: Filter[];
	order?: { column: string; down: boolean };
	from?: number;
}

export interface Line {
	/** In the order of `columns`; null is empty. */
	cells: (string | null)[];
	/** What a foreign key points to is called, by column. */
	names: Record<string, string>;
	/** Columns whose value goes on. */
	cut: string[];
	/** Columns whose value was kept back in this row alone. */
	hidden: string[];
}

export interface Lines {
	columns: string[];
	rows: Line[];
	from: number;
	more: boolean;
	total: Rows | null;
}

export interface OpenLine extends Line {
	columns: string[];
	/** Rows of other tables tied to this one. */
	links: { table: string; column: string; value: string; count: number | null; more?: boolean }[];
}

export type Key = Record<string, string>;

const at = (name: string) => `/tables/${encodeURIComponent(name)}`;

/** Each reading of rows is recorded and holds customers' data: read once, when asked, and not kept. */
const ONCE = { staleTime: Number.POSITIVE_INFINITY, gcTime: 0, refetchOnWindowFocus: false, refetchOnReconnect: false } as const;

export const tableQueries = {
	list: () => queryOptions({ queryKey: ["tables"], queryFn: async () => (await v1<{ tables: TableRow[] }>("/tables")).tables, staleTime: 5_000 }),
	one: (name: string) => queryOptions({ queryKey: ["tables", name], queryFn: () => v1<TableInfo>(at(name)), staleTime: 5_000 }),
	lines: (name: string, look: Look, enabled: boolean) =>
		queryOptions({
			queryKey: ["table-lines", name, look],
			queryFn: ({ signal }) => v1<Lines>(`${at(name)}/rows`, { method: "POST", body: look, signal }),
			placeholderData: keepPreviousData,
			enabled,
			...ONCE,
		}),
	line: (name: string, key: Key | null) =>
		queryOptions({
			queryKey: ["table-line", name, key],
			queryFn: ({ signal }) => v1<OpenLine>(`${at(name)}/row`, { method: "POST", body: { key }, signal }),
			enabled: !!key,
			...ONCE,
		}),
};
