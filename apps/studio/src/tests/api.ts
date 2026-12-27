import { queryOptions, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { idPath, v1 } from "@/api/client";
import { HERE } from "@/lib/here";
import type { OpenFile } from "@/edit/api";

export interface TestFile {
	id: string;
	kind: "node" | "workflow";
	/** The file its cases are in. */
	file: string | null;
	cases: string[];
	/** Why the file does not read. */
	broken: string | null;
	last: { atMs: number; ok: boolean; failed?: string[]; stale: boolean } | null;
}

export interface CaseResult {
	name: string;
	ok: boolean;
	ms: number;
	message?: string;
}

export interface FaultResult {
	plan: string;
	/** An older app only says the plan, in words. */
	fault?: string;
	step?: string;
	status: string;
	problems: string[];
}

export type TestEvent =
	| { event: "start"; total: number }
	| { event: "file"; node: string }
	| { event: "case"; node: string; case: CaseResult }
	| { event: "fault"; total: number; outcome: FaultResult }
	| { event: "end"; ok: boolean; code?: string; message?: string; report?: { cleanStatus?: string; cleanError?: string; steps?: number; outcomes?: FaultResult[] } };

export type What = { kind: "cases" | "properties" | "proofs"; only: string[] } | { kind: "faults"; workflow: string };

export interface TestRun {
	id: string;
	state: "running" | "passed" | "failed" | "error" | "cancelled";
	what: What;
	passed: number;
	failed: number;
	total: number | null;
	startedAtMs: number;
	endedAtMs: number | null;
	events?: TestEvent[];
}

export interface WrittenCase {
	name: string;
	request?: { body?: unknown };
	expect?: { status?: number };
}

export const tests = {
	list: () => queryOptions({ queryKey: ["tests"], queryFn: () => v1<{ files: TestFile[]; runs: TestRun[] }>("/tests"), staleTime: 5_000 }),
	run: (id: string) => queryOptions({ queryKey: ["tests", "run", id], queryFn: () => v1<TestRun>(`/tests/runs/${id}`), staleTime: 60_000 }),
	/** The cases as the file has them, for what each expects. */
	written: (file: string) =>
		queryOptions({
			queryKey: ["tests", "file", file],
			queryFn: async (): Promise<WrittenCase[]> => {
				const { text } = await v1<OpenFile>(`/files/${idPath(file)}`);
				try {
					return JSON.parse(text ?? "{}").cases ?? [];
				} catch {
					return [];
				}
			},
		}),
};

export const startTests = (body: { kind: "cases"; only: string[] } | { kind: "faults"; workflow: string; case?: string }) => v1<TestRun>("/tests", { method: "POST", body });
export const stopTests = (id: string) => v1<TestRun>(`/tests/runs/${id}`, { method: "DELETE" });

export interface NewCase {
	workflow: string;
	name: string;
	run?: string;
	request?: { body?: unknown; params?: unknown; query?: unknown };
	expect?: { status?: number; body?: unknown };
	auth?: string;
	fill?: Record<string, unknown>;
}
export const addCase = (body: NewCase) => v1<{ file: string; hidden: string[] }>("/tests/cases", { method: "POST", body });

export const isOf = (run: TestRun, workflow: string) => (run.what.kind === "faults" ? run.what.workflow === workflow : run.what.kind === "cases" && (run.what.only.includes(workflow) || !run.what.only.length));

/** What a run of tests found, as it finds it. */
export function useTestRun(run: TestRun | undefined): { events: TestEvent[]; ended: boolean } {
	const cache = useQueryClient();
	const [seen, setSeen] = useState<{ id: string; events: TestEvent[] } | null>(null);
	const id = run?.id;
	useEffect(() => {
		if (!id) return;
		const events: TestEvent[] = [];
		// A run that ended is told whole and closed: one way to read both.
		const stream = new EventSource(`${HERE}/__blok/api/v1/tests/runs/${id}/live`);
		const hear = (event: Event) => {
			events.push(JSON.parse((event as MessageEvent<string>).data));
			setSeen({ id, events: [...events] });
		};
		for (const name of ["start", "file", "case", "fault"]) stream.addEventListener(name, hear);
		stream.addEventListener("end", (event) => {
			hear(event);
			stream.close();
			cache.invalidateQueries({ queryKey: ["tests"], exact: true });
		});
		return () => stream.close();
	}, [id, cache]);
	const events = seen && seen.id === id ? seen.events : [];
	return { events, ended: events.at(-1)?.event === "end" };
}
