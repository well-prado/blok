import { useQuery } from "@tanstack/react-query";
import { useEffect, useMemo, useRef } from "react";
import { idPath, v1 } from "@/api/client";
import type { Definition, WorkflowInfo } from "@/api/types";
import type { Block } from "@/canvas/graph";
import { Code, Skeleton } from "@/ds";
import { t } from "@/lib/lang";

export const CODE_WIDTH = 424;

/** The workflow's file. A block and its lines light up together. */
export function CodePanel({ workflow, definition, blocks, lit, draft, wrong, onPick, onHover }: { workflow: WorkflowInfo; definition: Definition; blocks: Block[]; lit: Block | undefined; draft?: string; /** The line with an error: the blocks of what runs are not in this text. */ wrong?: number; onPick: (id: string) => void; onHover: (id: string | null) => void }) {
	const file = workflow.file;
	const read = useQuery({
		queryKey: ["file", file, workflow.hash, wrong],
		queryFn: () => v1<{ text: string }>(`/files/${idPath(file ?? "")}`),
		enabled: !!file && draft === undefined,
		retry: false,
	});
	const box = useRef<HTMLElement>(null);
	const known = draft ?? read.data?.text;
	// An app that does not hand out its files still says what it loaded, on lines of its own.
	const text = known ?? (read.isError || !file ? JSON.stringify(definition, null, 2) : undefined);
	const lines = known === undefined ? undefined : wrong ? { first: wrong, last: wrong } : lit?.lines;
	const rows = useMemo(() => (text ?? "").replace(/\n$/, "").split("\n").map((line, index) => ({ text: line.replaceAll("\t", "  "), active: !!lines && index + 1 >= lines.first && index + 1 <= lines.last, wrong: index + 1 === wrong })), [text, lines, wrong]);

	const first = lines?.first;
	useEffect(() => {
		if (!first) return;
		const line = box.current?.querySelector<HTMLElement>(`[data-line="${first}"]`);
		const pane = line?.closest<HTMLElement>(".code-box");
		if (!line || !pane) return;
		const at = line.offsetTop - pane.offsetTop;
		if (at < pane.scrollTop || at > pane.scrollTop + pane.clientHeight - 80) pane.scrollTo({ top: at - 60, behavior: "smooth" });
	}, [first]);

	/** The smallest block that holds a line. */
	const at = (target: EventTarget) => {
		const number = target instanceof Element ? Number(target.closest<HTMLElement>("[data-line]")?.dataset.line) : 0;
		if (!number || wrong || known === undefined) return undefined;
		const holding = blocks.filter((block) => block.lines && block.lines.first <= number && number <= block.lines.last);
		return holding.sort((a, b) => size(a) - size(b))[0];
	};
	return (
		<section ref={box} className="pan code-panel" aria-label={t("Código")} onPointerMove={(event) => onHover(at(event.target)?.id ?? null)} onPointerLeave={() => onHover(null)} onClick={(event) => {
			const block = at(event.target);
			if (block && !getSelection()?.toString()) onPick(block.id);
		}}>
			{text === undefined ? (
				<div style={{ padding: 20, display: "flex", flexDirection: "column", gap: 14 }}>
					{[60, 180, 140, 220, 120].map((width) => (
						<Skeleton key={width} width={width} />
					))}
				</div>
			) : (
				<Code lines={rows} />
			)}
		</section>
	);
}

const size = (block: Block) => (block.lines ? block.lines.last - block.lines.first : Number.POSITIVE_INFINITY);
