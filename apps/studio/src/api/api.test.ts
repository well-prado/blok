import { afterEach, describe, expect, it, vi } from "vitest";
import { run, step } from "@/test/order";
import { idPath, renewsWith, search, takeKey, v1 } from "./client";
import { withNews } from "./live";

afterEach(() => {
	vi.unstubAllGlobals();
	sessionStorage.clear();
});

describe("the key", () => {
	it("leaves the address and stays in the tab", () => {
		history.replaceState(null, "", "/__blok/studio/map?x=1#key=abc&y=2");
		takeKey(location, history, sessionStorage);
		expect(location.href).toMatch(/\/map\?x=1#y=2$/);
		expect(sessionStorage.getItem("blok-studio-key")).toBe("abc");
	});
	it("goes with each request", async () => {
		sessionStorage.setItem("blok-studio-key", "abc");
		const ask = vi.fn(async (_url: string, _options: RequestInit) => new Response("{}"));
		vi.stubGlobal("fetch", ask);
		await v1("/runs");
		expect(ask.mock.calls[0]?.[1].headers).toMatchObject({ "x-blok-studio-key": "abc" });
	});
});

describe("a request", () => {
	it("takes an answer with nothing in it as done", async () => {
		vi.stubGlobal("fetch", async () => new Response(null, { status: 204 }));
		await expect(v1("/session", { method: "POST" })).resolves.toBeUndefined();
	});
	it("says that the app is gone", async () => {
		vi.stubGlobal("fetch", async () => Promise.reject(new TypeError("no")));
		await expect(v1("/runs")).rejects.toMatchObject({ status: 0, code: "offline" });
	});
	it("carries the app's own words, and copes with a page in their place", async () => {
		vi.stubGlobal("fetch", async () => new Response('{"error":"locked","message":"Uses a key"}', { status: 403 }));
		await expect(v1("/runs")).rejects.toMatchObject({ status: 403, code: "locked", message: "Uses a key" });
		vi.stubGlobal("fetch", async () => new Response("<html>", { status: 502 }));
		await expect(v1("/runs")).rejects.toMatchObject({ status: 502, code: "http_502" });
	});
	it("writes only the filters in use", () => {
		expect(search({ a: "", b: undefined, c: 0, tag: ["x:1", "y:2"] })).toBe("?c=0&tag=x%3A1&tag=y%3A2");
		expect(idPath("workflows/a b/c@1")).toBe("workflows/a%20b/c%401");
	});
});

describe("a token the repository's server refused", () => {
	const refused = () => new Response('{"error":"git_not_connected","message":"Refused"}', { status: 422 });
	it("is asked for once more, by all who failed together, and the request goes again", async () => {
		vi.useFakeTimers();
		let old = true;
		const renew = vi.fn(async () => void (old = false));
		const ask = vi.fn(async () => (old ? refused() : new Response('{"ok":true}')));
		vi.stubGlobal("fetch", ask);
		await expect(v1("/publish")).rejects.toMatchObject({ code: "git_not_connected" });
		expect(ask).toHaveBeenCalledTimes(1);
		renewsWith(renew);
		await expect(Promise.all([v1("/publish"), v1("/files/a")])).resolves.toEqual([{ ok: true }, { ok: true }]);
		expect(renew).toHaveBeenCalledTimes(1);
		// Refused with the newest one too: said, and not asked for again and again.
		vi.advanceTimersByTime(31_000);
		renew.mockImplementation(async () => {});
		old = true;
		for (const _ of [1, 2, 3]) await expect(v1("/publish")).rejects.toMatchObject({ code: "git_not_connected" });
		expect(renew).toHaveBeenCalledTimes(2);
		renewsWith(null);
		vi.useRealTimers();
	});
});

describe("news of a run", () => {
	const news = { runId: "run_1", path: "pix", state: "running" as const, atMs: 50 };
	it("adds a step it did not know", () => expect(withNews(run("running", []), news).steps.map((one) => one.path)).toEqual(["pix"]));
	it("changes one it knew, and keeps when it began", () => {
		const [one] = withNews(run("running", [step("pix", 0, 0)]), { ...news, state: "succeeded", durationMs: 9 }).steps;
		expect(one).toMatchObject({ state: "succeeded", durationMs: 9, startedAtMs: 1000 });
	});
});
