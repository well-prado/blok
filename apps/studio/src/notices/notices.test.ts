import { describe, expect, it } from "vitest";
import type { Notice } from "./api";
import { say } from "./words";

const notice = (kind: Notice["kind"], to: Notice["to"], more: Partial<Notice> = {}): Notice => ({ id: `${kind}:x`, kind, level: "problem", count: 1, read: false, title: "In English", to, ...more });

describe("a notice", () => {
	it("leads to the one stuck run, or to the list when there are more", () => {
		const to = { run: "run_1", workflow: "workflows/pedidos/pagar@1" };
		expect(say(notice("run_stuck", to))).toMatchObject({ text: "pagar ficou presa", link: { params: { id: "run_1" } } });
		expect(say(notice("run_stuck", to, { count: 2 }))).toMatchObject({ text: "pagar: 2 presas", link: { to: "/runs", search: { workflow: to.workflow } } });
	});
	it("says a connection's trouble, also when its name has a colon", () => {
		expect(say(notice("connection", { connection: "loja:asaas" }, { id: "connection:loja:asaas:expired:17" })).text).toBe("loja:asaas venceu");
	});
	it("says which file did not reload, and where", () => {
		expect(say(notice("not_reloaded", { file: "workflows/v1/a/pagar.json", line: 12 })).text).toBe("pagar.json tem um erro na linha 12");
		expect(say(notice("not_reloaded", {})).text).toBe("O último arquivo salvo tem um erro");
	});
	it("keeps the words of whoever wrote an alert's rule", () => {
		expect(say(notice("alert", { alert: "errors" }, { title: "Muitos erros" }))).toEqual({ text: "Muitos erros", color: "red", link: { to: "/panels/alerts" } });
	});
});
