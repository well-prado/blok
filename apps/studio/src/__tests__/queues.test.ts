import { formatRate, payloadPreview } from "@/lib/queues";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mockFetch = vi.fn();
vi.stubGlobal("fetch", mockFetch);
const api = await import("@/lib/api");

function jsonResponse(data: unknown, status = 200): Response {
	return {
		ok: status >= 200 && status < 300,
		status,
		statusText: status === 200 ? "OK" : "Error",
		json: () => Promise.resolve(data),
	} as unknown as Response;
}

describe("queues API (CLOUD-6)", () => {
	beforeEach(() => mockFetch.mockReset());
	afterEach(() => vi.restoreAllMocks());

	it("lists queues from /__blok/api/queues", async () => {
		mockFetch.mockResolvedValueOnce(jsonResponse({ queues: [], rateWindowMs: 300000, now: 1 }));
		const result = await api.fetchQueues();
		expect(result.rateWindowMs).toBe(300000);
		expect(mockFetch).toHaveBeenCalledWith("/__blok/api/queues", expect.any(Object));
	});

	it("reads a queue's dead letters with its name encoded", async () => {
		mockFetch.mockResolvedValueOnce(jsonResponse({ queue: "a/b", dead: [], limit: 50 }));
		await api.fetchDeadLetters("a/b");
		expect(mockFetch).toHaveBeenCalledWith("/__blok/api/queues/a%2Fb/dead?limit=50", expect.any(Object));
	});

	it("retries chosen ids or all", async () => {
		mockFetch.mockResolvedValue(jsonResponse({ queue: "emails", retried: 1, missing: [] }));
		await api.retryDeadLetters("emails", { ids: ["job_1"] });
		await api.retryDeadLetters("emails", { all: true });
		const [url, init] = mockFetch.mock.calls[0] as [string, RequestInit];
		expect(url).toBe("/__blok/api/queues/emails/retry");
		expect(init.method).toBe("POST");
		expect(JSON.parse(init.body as string)).toEqual({ ids: ["job_1"] });
		const second = mockFetch.mock.calls[1] as [string, RequestInit];
		expect(JSON.parse(second[1].body as string)).toEqual({ all: true });
	});

	it("surfaces 501 when the server has no queue store", async () => {
		mockFetch.mockResolvedValueOnce(jsonResponse({ error: "dispatch_store_not_configured" }, 501));
		await expect(api.fetchQueues()).rejects.toMatchObject({ status: 501 });
	});
});

describe("queue formatting", () => {
	it("formats the rate", () => {
		expect(formatRate(null)).toBe("—");
		expect(formatRate({ processed: 0, failed: 0, perMinute: 0 })).toBe("0/min");
		expect(formatRate({ processed: 1, failed: 0, perMinute: 0.2 })).toBe("0.20/min");
		expect(formatRate({ processed: 60, failed: 0, perMinute: 12 })).toBe("12.0/min");
	});

	it("previews a payload on one line", () => {
		expect(payloadPreview(null)).toBe("—");
		expect(payloadPreview({ to: "a@b.dev" })).toBe('{"to":"a@b.dev"}');
		expect(payloadPreview({ text: "x".repeat(200) }, 20).length).toBeLessThanOrEqual(21);
	});
});
