import { describe, expect, it } from "vitest";
import type { WorkflowInfo } from "@/api/types";
import { type Waiting, type WaitingFile, barred, withWaiting } from "./api";

const info = (id: string, file?: string): WorkflowInfo => ({ id, name: id, description: null, version: null, triggers: [], file });
const file = (path: string, action: WaitingFile["action"], more: Partial<WaitingFile> = {}): WaitingFile => ({ file: path, action, from: null, added: 1, removed: 0, outside: false, ...more });
const waiting = (more: Partial<Waiting>): Waiting => ({
	repository: "loja/app",
	branch: "blok-studio/main",
	into: "main",
	protected: false,
	ways: ["pull_request", "merge"],
	how: "pull_request",
	head: "c1",
	files: [],
	pull: null,
	tests: { state: "none", list: [] },
	conflict: false,
	problems: [],
	...more,
});
const problem = (severity: "error" | "warning") => ({ code: "x", severity, workflow: "workflows/a@1", at: null, step: null, field: null, message: "no", suggestion: null });

describe("what waits to be published", () => {
	it("is seen on the workflow it changes, and brings the new ones", () => {
		const all = withWaiting(
			[info("workflows/a@1", "workflows/v1/a/a.json"), info("workflows/b@1"), info("workflows/c@1"), info("workflows/d@1")],
			waiting({
				files: [
					file("workflows/v1/a/a.json", "edit"),
					file("workflows/v1/b/b.json", "delete"),
					file("workflows/v1/loja/novo/novo.json", "move", { from: "workflows/v1/c/c.json" }),
					file("workflows/v1/e/e.test.json", "create"),
					file("queries/pedidos.sql", "create"),
					file("workflows/v1/f/f.json", "create", { outside: true }),
				],
			}),
		);
		expect(all.map((one) => [one.id, one.waits])).toEqual([
			["workflows/a@1", "changed"],
			["workflows/b@1", "gone"],
			["workflows/c@1", "gone"],
			["workflows/d@1", undefined],
			["workflows/loja/novo@1", "new"],
		]);
		expect(all.at(-1)?.draft).toBeUndefined();
	});

	it("leaves the list alone when nothing waits", () => {
		const known = [info("workflows/a@1")];
		expect(withWaiting(known, undefined)).toBe(known);
	});

	it("is not joined while a workflow has an error, the same place changed or a test did not pass", () => {
		const tests = (state: Waiting["tests"]["state"]) => ({ tests: { state, list: [] } });
		expect(barred(waiting({}))).toBeNull();
		expect(barred(waiting({ problems: [problem("warning")], ...tests("passed") }))).toBeNull();
		expect(barred(waiting({ problems: [problem("error")], ...tests("failed") }))).toBe("problems");
		expect(barred(waiting({ conflict: true }))).toBe("conflict");
		expect(barred(waiting({ conflict: null, ...tests("running") }))).toBe("running");
		expect(barred(waiting(tests("failed")))).toBe("failed");
		expect(barred(waiting(tests("unknown")))).toBeNull();
	});
});
