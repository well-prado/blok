import { describe, expect, it } from "vitest";
import type { RunRow } from "@/api/types";
import { share } from "@/ds";
import type { GroupPart, Schedule, StreamGroup } from "./api";
import { DAY, elsewhere, isBand, marksOf } from "./day";
import { moveTo } from "./move";
import { deadWords, jobName, progressOf } from "./words";

describe("the pieces of a queue", () => {
	const piles = (...many: number[]) => many.map((one) => ({ color: "green" as const, many: one }));
	it("is one for each message while they fit", () => expect(share(piles(4, 18, 0), 44)).toEqual([4, 18, 0]));
	it("shares the room when they do not, and never hides the few", () => {
		const counts = share(piles(1, 5000, 2), 44);
		expect(counts).toEqual([1, 42, 1]);
	});
	it("fills no more than the room", () => {
		for (const many of [[100, 100, 100], [45, 0, 0], [1, 1, 900]]) expect(share(piles(...many), 44).reduce((a, b) => a + b)).toBeLessThanOrEqual(44);
	});
});

describe("a dead letter", () => {
	it("goes by its name, or by what it carries", () => {
		expect(jobName({ id: "vendedor_311", payload: {} })).toBe("vendedor_311");
		expect(jobName({ id: "run_17_ab:enfileirar[0]", payload: { pedido: 4790 } })).toBe("{ pedido: 4790 }");
	});
	it("counts", () => expect([deadWords(1), deadWords(1200)]).toEqual(["1 morto", "1.200 mortos"]));
});

describe("how a group goes", () => {
	const part = (over: Partial<GroupPart>): GroupPart => ({ partition: 0, nextOffset: 10, head: 10, lag: 0, worker: "w", attempts: 0, error: null, runId: null, ...over });
	const group = (...partitions: GroupPart[]): StreamGroup => ({ group: "g", workflow: null, lag: partitions.reduce((sum, one) => sum + one.lag, 0), partitions });
	it("is up to date, behind, stopped or without a worker", () => {
		expect(progressOf(group(part({})))).toMatchObject({ word: "em dia", percent: 100 });
		expect(progressOf(group(part({ nextOffset: 5, lag: 5 }), part({})))).toMatchObject({ word: "5 atrás", percent: 75, offset: 15 });
		expect(progressOf(group(part({ lag: 5, error: { message: "Não respondeu." }, runId: "r" })))).toMatchObject({ word: "parado", color: "red", why: "Não respondeu.", runId: "r" });
		expect(progressOf(group(part({ lag: 5, worker: null })))).toMatchObject({ word: "sem worker" });
	});
	it("nobody wrote to yet is up to date", () => expect(progressOf(group())).toMatchObject({ word: "em dia", percent: 100 }));
	it("moves to where the person says", () => {
		expect(moveTo("earliest", "", "", 0)).toEqual({ to: "earliest" });
		expect(moveTo("offset", "", "12", 1)).toEqual({ to: { offset: 12 }, partition: 1 });
		expect([moveTo("offset", "", "-1", 0), moveTo("time", "", "", 0)]).toEqual([null, null]);
		expect(moveTo("time", "2026-01-01T00:00:00Z", "", 0)).toEqual({ to: { time: "2026-01-01T00:00:00.000Z" } });
	});
});

describe("a clock's day", () => {
	const from = Date.UTC(2026, 0, 5, 3);
	const hour = DAY / 24;
	const clock = (every: number, over: Partial<Schedule> = {}): Schedule => ({
		workflow: "workflows/a@1",
		schedule: "",
		timezone: "America/Sao_Paulo",
		next: Array.from({ length: 50 }, (_, index) => ({ at: "", unixMs: from + 12 * hour + index * every })),
		started: true,
		late: null,
		lastRun: null,
		...over,
	});
	const run = (id: string, at: number, status: RunRow["status"]) => ({ id, workflow: "workflows/a@1", status, startedAtMs: from + at }) as RunRow;
	it("marks what ran, what is late and what comes, of today alone", () => {
		const marks = marksOf(clock(6 * hour, { late: { at: "", unixMs: from + 9 * hour } }), [run("a", 6 * hour, "completed"), run("b", 7 * hour, "failed"), run("old", -hour, "completed")], from);
		expect(marks.map((mark) => [Math.round(mark.at), mark.color])).toEqual([
			[25, "green"],
			[29, "red"],
			[38, "red"],
			[50, "port"],
			[75, "port"],
		]);
	});
	it("that strikes each minute is a band with only its failures", () => {
		const often = clock(60_000);
		expect(isBand(often)).toBe(true);
		expect(marksOf(often, [run("a", hour, "completed"), run("b", 2 * hour, "failed")], from).map((mark) => mark.key)).toEqual(["b"]);
	});
	it("says its city when the browser is at another hour", () => {
		const offset = -new Date(from).getTimezoneOffset();
		const text = (minutes: number) => `2026-01-05T00:00:00${minutes < 0 ? "-" : "+"}${String(Math.floor(Math.abs(minutes) / 60)).padStart(2, "0")}:${String(Math.abs(minutes) % 60).padStart(2, "0")}`;
		expect(elsewhere(clock(hour, { next: [{ at: text(offset), unixMs: from }] }))).toBeUndefined();
		expect(elsewhere(clock(hour, { next: [{ at: text(offset - 60), unixMs: from }] }))).toBe("Sao Paulo");
	});
});
