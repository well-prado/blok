import { describe, expect, it } from "vitest";
import type { Edge } from "./api";
import { addressesOf, covers, namesOf, valueOf } from "./words";
import { marked } from "./UpgradeDialog";

describe("a setting", () => {
	it("is said in a person's words", () => {
		expect(valueOf({ key: "retention.age", value: "30d" })).toBe("30 dias");
		expect(valueOf({ key: "retention.age", value: "off" })).toBe("para sempre");
		expect(valueOf({ key: "defaults.timeout", value: { running: "1m" } })).toBe("1 minuto rodando");
		expect(valueOf({ key: "redact", value: [] })).toBe("nada");
	});
	it("takes names with commas, spaces or lines, each once", () => {
		expect(namesOf(" cpf, telefone\ncpf ")).toEqual(["cpf", "telefone"]);
	});
});

describe("the addresses", () => {
	const edge: Edge = {
		enabled: true,
		routes: [
			{ hosts: ["a.loja.com", "b.loja.com"], upstreams: [{ address: "127.0.0.1:8080", reachable: true }], static: null },
			{ hosts: ["c.outra.com"], upstreams: [{ address: "127.0.0.1:9", reachable: false }], static: null },
		],
		certificates: [{ file: "a.pem", hosts: ["*.loja.com"], daysLeft: 12, expiresSoon: true }],
		uncoveredHosts: ["c.outra.com"],
		acme: null,
	};
	it("says what is wrong with each", () => {
		expect(addressesOf(edge).map((one) => [one.host, one.trouble, one.daysLeft])).toEqual([
			["a.loja.com", null, 12],
			["b.loja.com", null, 12],
			["c.outra.com", "não responde", null],
		]);
	});
	it("a star stands for one name only", () => {
		expect([covers("*.loja.com", "a.loja.com"), covers("*.loja.com", "a.b.loja.com"), covers("*.loja.com", "loja.com")]).toEqual([true, false, false]);
	});
});

it("marks the lines that only one version of a file has", () => {
	expect(marked("a\nb", "a\nc").map((line) => line.active)).toEqual([false, true]);
});
