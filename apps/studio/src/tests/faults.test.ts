import { describe, expect, it } from "vitest";
import type { FaultResult } from "./api";
import { faultLines, plainError, saidOf } from "./faults";

const result = (plan: string, fault: string, step: string, problems: string[] = []): FaultResult => ({ plan, fault, step, status: "completed", problems });

describe("faultLines", () => {
	it("has a line for each block, then for each undo", () => {
		const lines = faultLines([result("crash before step with effects #1", "crashBefore", "pix"), result("step delivered twice: #1", "stepTwice", "pix", ["ran twice"]), result("undo delivered twice: #1", "undoTwice", "undo:pix:devolver"), result("step fails for good: #2", "fail", "recibo")]);
		expect(lines.map((line) => line.name)).toEqual(["pix", "recibo", "desfazer pix"]);
		expect(lines[0]?.cells.get("stepTwice")?.problems).toEqual(["ran twice"]);
		expect(lines[2]?.cells.has("stepTwice")).toBe(true);
	});

	it("keeps the item that broke when a block ran for many", () => {
		const lines = faultLines([result("", "fail", "send[0]", ["broke"]), result("", "fail", "send[1]")]);
		expect(lines).toHaveLength(1);
		expect(lines[0]?.cells.get("fail")?.problems).toEqual(["broke"]);
	});

	it("reads an older app, which only says the plan", () => {
		const [line] = faultLines([{ plan: "crash after step with effects #2", status: "completed", problems: [] }]);
		expect(line?.name).toBe("passo 2");
		expect(line?.cells.has("crashAfter")).toBe(true);
	});
});

it("says what was wanted and what came", () => {
	expect(saidOf("expected status 409\n  got 200: {}")).toEqual([
		{ text: "status 409", change: "-" },
		{ text: "200: {}", change: "+" },
	]);
});

it("leaves the code and the workflow out of an error", () => {
	expect(plainError("[wait_timeout] (workflows/a@1): No signal came")).toBe("No signal came");
});
