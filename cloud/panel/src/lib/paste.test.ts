import { fillRows, parsePasted } from "./paste";

test("parsePasted reads a JSON object or .env lines, and leaves a plain value alone", () => {
	expect(parsePasted('{"apiKey":"k","baseUrl":"https://x"}')).toEqual({ apiKey: "k", baseUrl: "https://x" });
	expect(parsePasted('# psp\nexport API_KEY="k 1"\nBASE_URL=https://x # prod\n')).toEqual({ API_KEY: "k 1", BASE_URL: "https://x" });
	expect(parsePasted("just-a-token")).toBeNull();
	expect(parsePasted("[1,2]")).toBeNull();
});

test("fillRows matches field names loosely and drops the empty starter row", () => {
	expect(fillRows([["", ""]], { API_KEY: "k" })).toEqual([["API_KEY", "k"]]);
	expect(fillRows([["apiKey", ""], ["baseUrl", ""]], { API_KEY: "k", "base-url": "u" })).toEqual([
		["apiKey", "k"],
		["baseUrl", "u"],
	]);
});
