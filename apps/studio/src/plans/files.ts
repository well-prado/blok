import type { PlanFile } from "@/api/plans";
import type { CodeLine } from "@/ds";

export type Kind = "nodes" | "workflows" | "queries" | "migrations" | "changed" | "other";

const ORDER: Kind[] = ["workflows", "nodes", "queries", "migrations", "changed", "other"];

function kindOf({ file, change }: PlanFile): Kind {
	if (change !== "added") return "changed";
	if (/^nodes\/.*\.contract\.json$/.test(file)) return "nodes";
	if (/^workflows\/(?!.*\.test\.json$)/.test(file)) return "workflows";
	if (/^queries\//.test(file)) return "queries";
	if (/^migrations\//.test(file)) return "migrations";
	return "other";
}

/** The files of a plan by what they are to a person: a block counts once, by its contract. */
export function groups(files: PlanFile[]): [Kind, PlanFile[]][] {
	const by = Map.groupBy(files, kindOf);
	return ORDER.flatMap((kind) => {
		const found = by.get(kind);
		return found ? [[kind, found] as [Kind, PlanFile[]]] : [];
	});
}

/** A unified diff as lines, without its head. */
export function diffLines(diff: string): CodeLine[] {
	const lines = diff.replace(/\n$/, "").split("\n");
	const first = lines.findIndex((line) => line.startsWith("@@"));
	return lines.slice(first + 1).map((line) => {
		if (line.startsWith("@@")) return { text: "⋯" };
		const change = line[0] === "+" || line[0] === "-" ? line[0] : undefined;
		return { text: line.slice(1), change };
	});
}

/** What the terminal's command said is left to do: the connections to make, by provider, and its other steps. */
export function left(said = ""): { connect: string[]; steps: string[] } {
	const steps = said
		.split("\n")
		.filter((line) => line.startsWith("Next: ") && !line.startsWith("Next: blokctl connection add"))
		.map((line) => line.slice(6));
	return { connect: [...new Set([...said.matchAll(/^(?:Next|Connection "[^"]+"): blokctl connection add (\S+)/gm)].map(([, provider = ""]) => provider))], steps };
}
