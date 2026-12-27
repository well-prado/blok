import type { Definition } from "@/api/types";
import { type Place, type Written, entryAt } from "@/edit/change";
import { t } from "@/lib/lang";

declare module "@tanstack/react-router" {
	interface HistoryState {
		/** Asking in words on the workflow of the page. The words stay out of the address: they may name somebody. */
		asking?: Asking;
	}
}

export interface Asking {
	/** What is already written in the field. Only the person sends it. */
	words?: string;
}

/** What the choice of a block is for. */
export type Picking = { place: Place } | { swap: string } | { undoOf: string };

const nameAt = (definition: Definition, at: string) => {
	const { name } = entryAt(definition, at) as Written;
	return typeof name === "string" && name ? name : undefined;
};

/** The words typed where a block was being chosen, saying where that is: the AI sees the workflow, not the place that was open. */
export function wordsAt(definition: Definition, picking: Picking, words: string): string {
	if ("swap" in picking) {
		const name = nameAt(definition, picking.swap);
		return name ? t("No lugar de {name}: {words}", { name, words }) : words;
	}
	if ("undoOf" in picking) {
		const name = nameAt(definition, picking.undoOf);
		return name ? t("Para desfazer {name}: {words}", { name, words }) : words;
	}
	const { list, index } = picking.place;
	if (list.endsWith("/+beside")) {
		const name = nameAt(definition, list.slice(0, -"/+beside".length));
		return name ? t("Junto com {name}: {words}", { name, words }) : words;
	}
	const before = nameAt(definition, `${list}/${index - 1}`);
	if (before) return t("Depois de {name}: {words}", { name: before, words });
	const after = nameAt(definition, `${list}/${index}`);
	return after ? t("Antes de {name}: {words}", { name: after, words }) : words;
}
