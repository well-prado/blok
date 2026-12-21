import { describe, expect, it } from "vitest";
import { toCatalogEntry } from "./api";

describe("toCatalogEntry", () => {
	it("reads a BLOK 3 contract as a palette entry, with the interface it implements", () => {
		const entry = toCatalogEntry({
			id: "smtp/send@1",
			description: "Sends one email.",
			input: { type: "object" },
			implements: "email/send@1",
		});
		expect(entry).toMatchObject({
			name: "smtp/send@1",
			ref: "smtp/send@1",
			description: "Sends one email.",
			inputSchema: { type: "object" },
			implements: "email/send@1",
		});
	});

	it("keeps an entry that already has a ref", () => {
		const entry = { name: "greet", ref: "runtime.bun:greet" };
		expect(toCatalogEntry(entry)).toBe(entry);
	});
});
