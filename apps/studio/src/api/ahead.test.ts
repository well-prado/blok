import { QueryClient } from "@tanstack/react-query";
import { afterEach, expect, it, vi } from "vitest";
import { readAhead } from "./ahead";

afterEach(() => void vi.unstubAllGlobals());

const asked = (path: string) => {
	const fetched = vi.fn(async (_url: string) => Response.json({ workflows: [] }));
	vi.stubGlobal("fetch", fetched);
	readAhead(new QueryClient(), path);
	return fetched.mock.calls.map(([url]) => url.replace("/__blok/api/v1", ""));
};

it("asks at once for what the first screen shows", () => {
	expect(asked("/map")).toEqual(["/workflows", "/map"]);
	expect(asked("/")).toEqual(["/workflows", "/map"]);
	expect(asked("/w/workflows/pedidos/pagar@1")).toEqual(["/workflows", "/workflows/workflows/pedidos/pagar%401"]);
	expect(asked("/settings")).toEqual(["/workflows"]);
});
