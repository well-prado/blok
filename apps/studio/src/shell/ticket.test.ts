import { afterEach, describe, expect, it, vi } from "vitest";
import { placeOf } from "@/lib/here";
import { hasPlace } from "./areas";
import { NoPanel, askTicket, enter, needsTicket } from "./ticket";

const PANEL = "https://cloud.example.com";

/** A window in a frame, whose panel answers `replies` when asked. */
function framed(replies: { source?: unknown; origin?: string; data?: unknown }[]) {
	const listeners = new Set<(event: unknown) => void>();
	const around = {
		postMessage: vi.fn((_said: unknown, _to: string) => {
			for (const reply of replies) for (const hear of [...listeners]) hear({ source: around, origin: PANEL, ...reply });
		}),
	};
	const here = {
		parent: around,
		addEventListener: (_: string, hear: (event: unknown) => void) => listeners.add(hear),
		removeEventListener: (_: string, hear: (event: unknown) => void) => listeners.delete(hear),
	};
	return { here: here as unknown as Window, around, listeners };
}

const ticket = (text: string) => ({ type: "blok-studio:ticket", ticket: text });

afterEach(() => vi.useRealTimers());

describe("a ticket", () => {
	it("is asked of the panel and of nobody else", async () => {
		const { here, around, listeners } = framed([{ data: ticket("t1") }]);
		await expect(askTicket(PANEL, here)).resolves.toBe("t1");
		expect(around.postMessage).toHaveBeenCalledWith({ type: "blok-studio:ticket" }, PANEL);
		expect(listeners.size).toBe(0);
	});
	it("is taken from the panel and from nobody else", async () => {
		const { here } = framed([
			{ origin: "https://evil.example", data: ticket("no") },
			{ source: {}, data: ticket("no") },
			{ data: { type: "other", ticket: "no" } },
			{ data: { type: "blok-studio:ticket", ticket: 7 } },
			{ data: null },
			{ data: ticket("yes") },
		]);
		await expect(askTicket(PANEL, here)).resolves.toBe("yes");
	});
	it("does not come where there is no panel, or it is silent", async () => {
		const alone = {} as { parent: unknown };
		alone.parent = alone;
		await expect(askTicket(PANEL, alone as unknown as Window)).rejects.toBeInstanceOf(NoPanel);
		vi.useFakeTimers();
		const { here, listeners } = framed([]);
		const asked = expect(askTicket(PANEL, here)).rejects.toBeInstanceOf(NoPanel);
		await vi.advanceTimersByTimeAsync(31_000);
		await asked;
		expect(listeners.size).toBe(0);
	});
});

describe("a page in a panel", () => {
	it("asks for a ticket even where somebody's session is still open", async () => {
		const open = { ticketsFrom: PANEL, signedIn: true };
		expect(needsTicket(open)).toBe(true);
		expect(needsTicket({ ticketsFrom: null, signedIn: true })).toBe(false);
		const { here } = framed([{ data: ticket("mine") }]);
		vi.stubGlobal("window", here);
		const asked = vi.fn(async (_url: string, _ask: RequestInit) => new Response(null, { status: 204 }));
		vi.stubGlobal("fetch", asked);
		await enter(PANEL);
		vi.unstubAllGlobals();
		expect(asked.mock.calls[0]?.[1].body).toBe('{"ticket":"mine"}');
		expect(needsTicket(open)).toBe(false);
		expect(needsTicket({ ...open, signedIn: false })).toBe(true);
	});
});

describe("where the Studio is", () => {
	it("knows the project before it, and an app with none", () => {
		expect(placeOf("/p_1/__blok/studio/map")).toBe("/p_1");
		expect(placeOf("/__blok/studio/w/x")).toBe("");
		expect(placeOf("/__blok/studio/w/a/__blok/b")).toBe("");
	});
});

describe("a Studio inside the panel", () => {
	it("leaves out what only the app has", () => {
		const inside = { ticketsFrom: PANEL };
		expect(["/map", "/runs", "/queues", "/blocks", "/settings"].every((to) => hasPlace(inside, to))).toBe(true);
		expect(["/connections", "/panels", "/panels/logs", "/blocks/templates", "/settings/languages"].some((to) => hasPlace(inside, to))).toBe(false);
		const more = { ...inside, shows: { connections: true, panels: true } };
		expect(["/connections", "/panels/logs"].every((to) => hasPlace(more, to))).toBe(true);
		expect(hasPlace(more, "/blocks/templates")).toBe(false);
		expect(hasPlace({}, "/panels") && hasPlace(undefined, "/connections")).toBe(true);
	});
});
