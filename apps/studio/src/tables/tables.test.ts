import { describe, expect, it } from "vitest";
import { facesOf } from "./Cards";
import type { Line, TableColumn } from "./api";
import { asJson, atRight, cellText, dateText, filterText, groupsOf, keyOf, kindOf, opsFor, orderOf, pageText, rowsText, stamp } from "./words";

const column = (name: string, kind: TableColumn["kind"], more: Partial<TableColumn> = {}): TableColumn => ({ name, kind, type: kind, nullable: false, key: false, pointsTo: null, hidden: false, ...more });
const line = (cells: Line["cells"], more: Partial<Line> = {}): Line => ({ cells, names: {}, cut: [], hidden: [], ...more });
const NOW = new Date(2026, 11, 26, 15, 0, 0).getTime();

const id = column("id", "number", { key: true, type: "INTEGER" });
const cliente = column("cliente", "number", { pointsTo: { table: "clientes", column: "id" } });
const estado = column("estado", "text");
const total = column("total", "number");
const criado = column("criado", "time");
const token = column("pix_token", "text", { hidden: true });

describe("a column", () => {
	it("says what it holds in a word", () => {
		expect(kindOf({ kind: "number", type: "BIGINT" })).toBe("inteiro");
		expect(kindOf({ kind: "number", type: "numeric(20,2)" })).toBe("número");
		expect(kindOf({ kind: "other", type: "TSVECTOR" })).toBe("tsvector");
	});
	it("offers only the conditions the server takes", () => {
		expect(opsFor(estado)).toEqual(["is", "isNot", "contains"]);
		expect(opsFor(column("itens", "json"))).toEqual(["empty", "filled"]);
		expect(opsFor(column("pago_at", "time", { nullable: true }))).toEqual(["is", "isNot", "over", "under", "empty", "filled"]);
	});
	it("puts amounts at the right, not ids nor moments", () => {
		expect([id, cliente, total, column("paid_at", "number")].map(atRight)).toEqual([false, false, true, false]);
	});
	it("comes newest first until somebody asks otherwise", () => {
		expect(orderOf({}, [estado, id])).toEqual({ column: "id", down: true });
		expect(orderOf({ order: { column: "total", down: false } }, [id])).toEqual({ column: "total", down: false });
		expect(orderOf({}, [estado])).toBeUndefined();
	});
});

describe("a value", () => {
	it("tells a date as people do, and keeps the hour of one with no zone", () => {
		expect(dateText("2026-12-26 10:30:12", NOW)).toBe("26 dez, 10:30:12");
		expect(dateText("2026-12-25", NOW)).toBe("ontem");
		expect(dateText("2025-02-03", NOW)).toBe("3 fev 2025");
		expect(dateText("amanhã", NOW)).toBe("amanhã");
	});
	it("tells a moment with a zone in the hour of who reads", () => {
		const at = new Date(2026, 11, 26, 9, 5, 7);
		const utc = at.toISOString();
		expect(dateText(utc, NOW)).toBe("hoje, 09:05:07");
		expect(dateText(utc.replace("Z", "+00"), NOW)).toBe("hoje, 09:05:07");
		const east = new Date(at.getTime() + 5.5 * 3_600_000).toISOString().replace("Z", "+05:30");
		expect(dateText(east, NOW)).toBe("hoje, 09:05:07");
	});
	it("reads a moment kept as a number only where the name says so", () => {
		const ms = String(new Date(2026, 11, 26, 9, 0, 0).getTime());
		expect(stamp(column("created_ms", "number"), ms, NOW)).toBe("hoje, 09:00:00");
		expect(stamp(column("paid_at", "number"), ms.slice(0, 10), NOW)).toBe("hoje, 09:00:00");
		expect(stamp(column("telefone", "number"), ms, NOW)).toBeUndefined();
		expect(stamp(column("timeout_ms", "number"), "30000", NOW)).toBeUndefined();
	});
	it("says yes and no", () => {
		expect(cellText(column("ativo", "bool"), "1", NOW)).toBe("sim");
		expect(cellText(column("ativo", "bool"), "false", NOW)).toBe("não");
	});
});

describe("the words around the rows", () => {
	it("says a filter whole", () => {
		expect(filterText({ column: "estado", op: "is", value: "pago" })).toBe("estado é pago");
		expect(filterText({ column: "cupom", op: "empty", value: "" })).toBe("cupom está vazio");
		expect(filterText({ column: "ativo", op: "is", value: "true" }, column("ativo", "bool"))).toBe("ativo é sim");
	});
	it("says how sure a count is", () => {
		expect(rowsText({ count: 48210, sure: "exact" })).toBe("48.210");
		expect(rowsText({ count: 48210, sure: "guess" })).toBe("≈ 48.210");
		expect(rowsText({ count: 10000, sure: "atLeast" })).toBe("10.000+");
		expect(rowsText(null)).toBe("");
	});
	it("says where the page is", () => {
		const rows = Array.from({ length: 50 }, () => line([]));
		expect(pageText({ columns: [], rows, from: 0, more: true, total: { count: 48210, sure: "exact" } })).toBe("1 a 50 de 48.210");
		expect(pageText({ columns: [], rows, from: 50, more: true, total: null })).toBe("51 a 100");
		expect(pageText({ columns: [], rows: rows.slice(0, 1), from: 0, more: false, total: null })).toBe("1 linha");
	});
	it("puts the app's tables before those of its blocks", () => {
		const table = (name: string, block: string | null) => ({ name, block, rows: null, writes: [], reads: [] });
		expect(groupsOf([table("auth_users", "@blok/auth"), table("pedidos", null)]).map((group) => group.title)).toEqual(["Do app", "Do bloco auth"]);
	});
});

describe("a row", () => {
	const shown = ["id", "cliente", "estado", "total", "criado"];
	const columns = [id, cliente, estado, total, criado, token];
	const one = line(["7", "118", "pago", "12345678901234567890", null]);
	it("is named by its whole key, or by nothing", () => {
		expect(keyOf(one, shown, columns)).toEqual({ id: "7" });
		expect(keyOf(one, shown, [estado])).toBeNull();
		expect(keyOf(line(one.cells, { cut: ["id"] }), shown, columns)).toBeNull();
	});
	it("is copied without what is kept back, and loses no digit", () => {
		expect(JSON.parse(asJson(one, shown, columns))).toEqual({ id: 7, cliente: 118, estado: "pago", total: "12345678901234567890", criado: null });
		expect(asJson(line(one.cells, { hidden: ["estado"] }), shown, columns)).not.toContain("estado");
	});
	it("shows on a phone its key, moment, whose it is, how much and a word", () => {
		expect(facesOf(columns).map((face) => face?.name)).toEqual(["id", "criado", "cliente", "total", "estado"]);
	});
});
