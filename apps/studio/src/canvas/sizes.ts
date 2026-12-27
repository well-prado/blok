import type { ReactNode } from "react";
import type { Block } from "./graph";
import { type Preview, previewHeight } from "./preview";

/** What an open block shows beside its result. */
export interface Fact {
	label: string;
	text: string;
	fromData?: boolean;
	/** The whole value, shown when the fact is pressed. */
	whole?: unknown;
}

export interface Opened {
	facts: Fact[];
	action?: { icon: "play" | "right"; text: string; run: () => void };
	/** What a person fills in, in the place of the facts. It says how much room it takes. */
	form?: { body: ReactNode; w: number; h: number; /** It takes the whole block, under its name. */ whole?: boolean };
	/** The fact whose whole value shows. */
	shown?: number;
}

export const FACTS_WIDTH = 236;
const MOST_FACTS = 7;
const WHOLE = 200;
const HEAD = 64;

export const factsHeight = (facts: number) => Math.min(facts, MOST_FACTS) * 62 - 10;

export function widthOf(block: Block, preview: Preview | null): number {
	switch (block.kind) {
		case "start":
			return 104;
		case "decision":
			return 84;
		case "transaction":
			return 212;
		case "wait":
			return 168;
		default:
			return preview?.kind === "text" || preview?.kind === "error" ? 212 : preview?.kind === "image" ? 192 : 196;
	}
}

const ROW_LINE = 80;
const ROW_BARE = 58;

export function heightOf(block: Block, preview: Preview | null, line: (step: Block) => string): number {
	switch (block.kind) {
		case "start":
			return block.start?.shape === "hex" ? 116 : 104;
		case "decision":
			return 84;
		case "transaction": {
			const rows = (block.steps ?? []).map((step) => (line(step) ? ROW_LINE : ROW_BARE));
			return 20 + rows.reduce((sum, row) => sum + row, 0) + 9 * Math.max(0, rows.length - 1);
		}
		default: {
			const body = previewHeight(preview);
			return HEAD + (body ? 14 + body : 0);
		}
	}
}

export function openSize(block: Block, preview: Preview | null, opened: Opened): { w: number; h: number } {
	if (opened.form && (block.kind === "new" || opened.form.whole)) return { w: opened.form.w, h: opened.form.h };
	const own = block.kind === "decision" ? 196 : widthOf(block, preview);
	const shown = opened.facts[opened.shown ?? -1]?.whole !== undefined;
	const facts = 14 + 32 + 10 + factsHeight(opened.facts.length) + (shown ? WHOLE + 10 : 0) + (opened.action ? 54 : 0) + 16;
	if (opened.form) return { w: (block.kind === "start" ? 150 : own) + 32 + opened.form.w, h: Math.max(opened.form.h + 60, HEAD + 14 + previewHeight(preview) + 16) };
	return { w: own + 32 + FACTS_WIDTH + (shown ? 84 : 0), h: Math.max(facts, HEAD + 14 + previewHeight(preview) + 16) };
}
