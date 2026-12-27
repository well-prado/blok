import type { RunDetail, RunStatus, RunStep } from "@/api/types";
import { stepName } from "@/lib/names";
import type { Block, Graph } from "./graph";
import type { Wire } from "./layout";
import { isOpen } from "./silhouette";

/** When something happened, in seconds of the film: long waits are short there. */
export interface Track {
	start: number;
	end: number;
	how: "done" | "failed" | "open" | "passed" | "interrupted" | "stopped";
	undo?: { start: number; end: number; failed: boolean };
}

/** What a run did in one block: a step that ran for each item has many. */
export interface Record {
	steps: RunStep[];
	startMs: number;
	endMs: number;
	how: Track["how"];
	undo?: { startMs: number; endMs: number; failed: boolean };
}

export interface Play {
	tracks: Map<string, Track>;
	records: Map<string, Record>;
	/** The run's last moment so far; the film ends there. */
	end: number;
	/** The width of the timeline: an open run leaves room for what comes. */
	span: number;
	open: boolean;
	ticks: { at: number; ms: number }[];
}

export type Look = "idle" | "pend" | "skip" | "run" | "done" | "fail" | "undo" | "undone";

const bare = (path: string) => path.replace(/\[\d+\]/g, "");

/** Every step of the run by the block it belongs to. */
function stepsByBlock(graph: Graph, steps: RunStep[]): Map<string, RunStep[]> {
	const byPath = new Map<string, string>();
	for (const block of graph.blocks.values()) if (block.path) byPath.set(block.path, block.id);
	const found = new Map<string, RunStep[]>();
	for (const step of steps) {
		if (step.kind === "undo") continue;
		let path = bare(step.path);
		// `pay:charge` is inside the workflow that `pay` calls.
		while (!byPath.has(path) && path.includes(":")) path = path.slice(0, path.lastIndexOf(":"));
		const id = byPath.get(path);
		if (id) found.set(id, [...(found.get(id) ?? []), step]);
	}
	return found;
}

const signalAt = (step: RunStep) => {
	const value = step.output.value as { at?: unknown } | null | undefined;
	return typeof value?.at === "number" ? value.at : undefined;
};

/** A person ended these: what was under way did not fail. */
const STOPPED: RunStatus[] = ["cancelled", "abandoned", "stopped"];

function howOf(steps: RunStep[], status: RunStatus): Track["how"] {
	const cut = STOPPED.includes(status) ? "stopped" : "interrupted";
	if (steps.some((step) => step.state === "failed")) return "failed";
	if (steps.some((step) => step.state === "running" || step.state === "waiting")) return isOpen(status) ? "open" : cut;
	return steps.some((step) => step.state === "interrupted") ? cut : "done";
}

export function recordsOf(graph: Graph, detail: RunDetail, now: number): Map<string, Record> {
	const { run } = detail;
	const last = run.endedAtMs ?? now;
	const records = new Map<string, Record>();
	let before = run.startedAtMs;
	const found = stepsByBlock(graph, detail.steps);
	for (const block of graph.blocks.values()) {
		const ran = (found.get(block.id) ?? []).filter((step) => step.state !== "not_run");
		if (!ran.length) continue;
		const how = howOf(ran, run.status);
		const starts = ran.map((step) => step.startedAtMs).filter((at) => at != null);
		// A wait says when its signal came, not when it began: that is where the step before it ended.
		const startMs = starts.length ? Math.min(...starts) : before;
		const ends = ran.map((step) => (step.startedAtMs != null && step.durationMs != null ? step.startedAtMs + step.durationMs : signalAt(step)));
		const endMs = how === "open" ? now : Math.max(startMs, ...ends.map((end) => end ?? (how === "done" ? startMs : last)));
		before = Math.max(before, endMs);
		records.set(block.id, { steps: ran, startMs, endMs, how });
	}
	addUndos(graph, detail, records, last);
	for (const block of graph.blocks.values()) {
		const inside = (block.steps ?? []).map((step) => records.get(step.id)).filter((one) => !!one);
		if (!inside.length) continue;
		const failed = inside.find((one) => one.how !== "done");
		const undos = inside.map((one) => one.undo).filter((undo) => !!undo);
		records.set(block.id, {
			steps: inside.flatMap((one) => one.steps),
			startMs: Math.min(...inside.map((one) => one.startMs)),
			endMs: Math.max(...inside.map((one) => one.endMs)),
			how: failed?.how ?? "done",
			undo: undos.length
				? { startMs: Math.min(...undos.map((one) => one.startMs)), endMs: Math.max(...undos.map((one) => one.endMs)), failed: undos.some((one) => one.failed) }
				: undefined,
		});
	}
	return records;
}

function addUndos(graph: Graph, detail: RunDetail, records: Map<string, Record>, last: number) {
	const byName = new Map<string, string>();
	for (const block of graph.blocks.values()) if (block.path && records.has(block.id)) byName.set(stepName(block.path), block.id);
	const put = (name: string, startMs: number, endMs: number, failed: boolean) => {
		const record = records.get(byName.get(name) ?? "");
		if (!record) return;
		const old = record.undo;
		record.undo = old
			? { startMs: Math.min(old.startMs, startMs), endMs: Math.max(old.endMs, endMs), failed: old.failed || failed }
			: { startMs, endMs, failed };
	};
	for (const step of detail.steps) {
		if (step.kind === "undo" && step.startedAtMs != null) {
			const name = bare(step.path).split(":")[1] ?? "";
			put(name, step.startedAtMs, step.startedAtMs + (step.durationMs ?? Math.max(0, last - step.startedAtMs)), step.state === "failed");
		}
	}
	for (const step of detail.steps) {
		const record = step.undo && records.get(byName.get(stepName(bare(step.path))) ?? "");
		if (!record) continue;
		if (record.undo) record.undo.failed ||= step.undo === "failed";
		else record.undo = { startMs: last, endMs: last, failed: step.undo === "failed" };
	}
}

/** How long a time is in the film: a day takes only a little longer than a minute. */
const shown = (ms: number) => 0.24 * Math.log10(1 + Math.max(0, ms));
const STEP = 0.32;
const PAUSE = 0.32;

/** The run as a film: what happened first comes first, and nothing takes too long. */
export function playOf(graph: Graph, wires: Wire[], detail: RunDetail, now = Date.now()): Play {
	const { run } = detail;
	const open = isOpen(run.status);
	const records = recordsOf(graph, detail, now);

	interface Moment {
		ms: number;
		kind: "start" | "end";
		put: (at: number) => void;
	}
	const moments: Moment[] = [];
	const tracks = new Map<string, Track>();
	const inTray = new Set([...graph.blocks.values()].flatMap((block) => (block.steps ?? []).map((step) => step.id)));
	const add = (startMs: number, endMs: number, track: { start: number; end: number }) => {
		moments.push({ ms: startMs, kind: "start", put: (at) => (track.start = at) });
		moments.push({ ms: endMs, kind: "end", put: (at) => (track.end = at) });
	};
	for (const [id, record] of records) {
		if (graph.blocks.get(id)?.steps) continue;
		const track: Track = { start: 0, end: 0, how: record.how };
		tracks.set(id, track);
		add(record.startMs, record.endMs, track);
		if (record.undo) {
			track.undo = { start: 0, end: 0, failed: record.undo.failed };
			add(record.undo.startMs, Math.max(record.undo.endMs, record.undo.startMs), track.undo);
		}
	}

	// At the same moment what ends comes before what starts, but a step still ends after its own start.
	const order = moments.map((moment, index) => ({ ...moment, index })).sort((a, b) => a.ms - b.ms || a.index - b.index);
	const ticks: Play["ticks"] = [{ at: PAUSE, ms: 0 }];
	let at = PAUSE;
	let running = 0;
	order.forEach((moment, index) => {
		const before = order[index - 1];
		const gap = moment.ms - (before?.ms ?? run.startedAtMs);
		if (moment.kind === "end") at += Math.max(before?.kind === "start" ? STEP : 0.04, shown(gap));
		else if (before && running === 0) at += Math.max(PAUSE, shown(gap) * 0.6);
		else if (before) at += gap > 1 ? Math.max(0.05, shown(gap) * 0.6) : 0;
		running += moment.kind === "start" ? 1 : -1;
		moment.put(at);
		const lastTick = ticks.at(-1);
		if (lastTick && moment.kind === "start" && moment.ms - run.startedAtMs > lastTick.ms * 2 + 20) ticks.push({ at, ms: moment.ms - run.startedAtMs });
	});
	const end = at + (open ? 0 : PAUSE);

	for (const block of graph.blocks.values()) {
		const inside = (block.steps ?? []).map((step) => tracks.get(step.id)).filter((one) => !!one);
		const record = records.get(block.id);
		if (!inside.length || !record) continue;
		const undos = inside.map((one) => one.undo).filter((undo) => !!undo);
		tracks.set(block.id, {
			start: Math.min(...inside.map((one) => one.start)),
			end: Math.max(...inside.map((one) => one.end)),
			how: record.how,
			undo: undos.length ? { start: Math.min(...undos.map((one) => one.start)), end: Math.max(...undos.map((one) => one.end)), failed: undos.some((one) => one.failed) } : undefined,
		});
	}
	for (const start of graph.starts) tracks.set(start.id, { start: 0, end: 0.05, how: "done" });
	passThrough(graph, wires, tracks, inTray, end, run.error ?? "");
	return { tracks, records, end, span: open ? end * 1.35 : end, open, ticks };
}

/** Decisions and steps that did not run have no time of their own: the run went through them. */
function passThrough(graph: Graph, wires: Wire[], tracks: Map<string, Track>, inTray: Set<string>, end: number, error: string) {
	const from = Map.groupBy(wires, (wire) => wire.from);
	const to = Map.groupBy(wires, (wire) => wire.to);
	const through = (block: Block | undefined) => block?.kind === "decision" || !!block?.when || !!block?.off;
	const nextStart = (id: string, seen = 0): number => {
		if (seen > 40) return Number.POSITIVE_INFINITY;
		const starts = (from.get(id) ?? []).map((wire) => tracks.get(wire.to)?.start ?? (through(graph.blocks.get(wire.to)) ? nextStart(wire.to, seen + 1) : Number.POSITIVE_INFINITY));
		return Math.min(Number.POSITIVE_INFINITY, ...starts);
	};
	for (const block of graph.blocks.values()) {
		if (tracks.has(block.id) || inTray.has(block.id)) continue;
		const before = (to.get(block.id) ?? []).map((wire) => ({ track: tracks.get(wire.from), wire })).filter(({ track }) => track && track.how !== "failed" && track.how !== "open");
		if (!before.length) continue;
		if (block.kind === "fail") {
			const elsewhere = before.every(({ wire }) => (from.get(wire.from) ?? []).some((other) => other.to !== block.id && Number.isFinite(tracks.get(other.to)?.start ?? nextStart(other.to))));
			if (!elsewhere && error.includes(block.name)) tracks.set(block.id, { start: end - 0.1, end, how: "failed" });
			continue;
		}
		if (!through(block)) continue;
		const start = Math.max(...before.map(({ track }) => track?.end ?? 0));
		const next = nextStart(block.id);
		// A branch the run did not take is not one it went through.
		if (block.kind !== "decision") {
			const other = before.some(({ wire }) => (from.get(wire.from) ?? []).some((one) => one.to !== block.id && tracks.has(one.to)));
			if (other || !Number.isFinite(next)) continue;
		}
		const room = (Number.isFinite(next) ? next : Math.min(end, start + PAUSE)) - start;
		if (room < 0) continue;
		tracks.set(block.id, { start: start + room * 0.4, end: start + room * 0.5, how: block.kind === "decision" ? "done" : "passed" });
	}
}

/** How a block looks at a moment of the film, and how far it is in what it does (0 to 1). */
export function lookAt(play: Play | null, id: string, at: number | null): { look: Look; part: number } {
	if (!play || at == null) return { look: "idle", part: 1 };
	const track = play.tracks.get(id);
	if (!track) return { look: at >= play.end ? "skip" : "pend", part: 0 };
	if (at < track.start) return { look: "pend", part: 0 };
	if (track.how === "passed") return { look: "skip", part: 0 };
	const { undo } = track;
	if (undo && at >= undo.start && at > track.end) {
		if (at >= undo.end) return undo.failed ? { look: "fail", part: 1 } : { look: "undone", part: 0 };
		return { look: "undo", part: 1 - (at - undo.start) / (undo.end - undo.start || 1) };
	}
	if (track.how === "open") return { look: "run", part: 1 };
	if (at < track.end) return { look: "run", part: (at - track.start) / (track.end - track.start || 1) };
	if (track.how === "stopped") return { look: "idle", part: 1 };
	return { look: track.how === "done" ? "done" : "fail", part: 1 };
}

/** The share of a wire the run has covered, and that the undo came back over. */
export function wireAt(play: Play | null, wire: Wire, at: number | null): { there: number; back: number } {
	const [a, b] = [play?.tracks.get(wire.from), play?.tracks.get(wire.to)];
	if (!a || !b || at == null || a.how === "failed" || a.how === "open") return { there: 0, back: 0 };
	const part = (start: number, end: number) => Math.max(0, Math.min(1, end > start ? (at - start) / (end - start) : at >= end ? 1 : 0));
	const there = b.start >= a.end ? part(a.end, b.start) : 0;
	const undo = a.undo && at > b.end ? part(Math.max(b.undo?.end ?? b.end, a.undo.start - PAUSE), a.undo.start) : 0;
	return { there, back: there >= 1 ? undo : 0 };
}
