import type { ReactNode } from "react";
import { Tile, cx, tone } from "@/ds";
import { duration } from "@/lib/format";
import { t } from "@/lib/lang";
import type { Block, Graph, Item, Sequence } from "./graph";
import { refOf } from "./graph";
import { type Look, type Play, lookAt } from "./play";
import { lineOf } from "./preview";
import type { Opened } from "./sizes";

const CLASS: Partial<Record<Look, string>> = { run: "s-run", done: "s-done", fail: "s-fail", undo: "s-undo", undone: "s-undone", skip: "s-skip", pend: "s-pend" };

interface Props {
	graph: Graph;
	/** The run to show, at its last moment. */
	play: Play | null;
	openId: string | null;
	opened: (block: Block) => Opened;
	onOpen: (id: string | null) => void;
}

/** The blocks one under the other, for a phone: the same workflow as the canvas, to read with a thumb. */
export function BlockList(p: Props) {
	return (
		<ol className="flow" aria-label={t("Blocos")}>
			{p.graph.starts.map((block) => (
				<Step key={block.id} {...p} block={block} />
			))}
			<Steps {...p} items={p.graph.items} />
		</ol>
	);
}

function ran(play: Play | null, item: Item): boolean {
	if (item.type === "fork") return item.lanes.some((lane) => lane.items.some((one) => ran(play, one)));
	return !!play?.records.has(item.block.id) || !!item.block.steps?.some((step) => play?.records.has(step.id));
}

function Steps({ items, ...p }: Props & { items: Sequence }): ReactNode {
	return items.map((item, index) => {
		if (item.type === "block") return <Step key={item.block.id} {...p} block={item.block} />;
		// Of a run, only the ways it went.
		const went = p.play ? item.lanes.filter((lane) => lane.items.some((one) => ran(p.play, one))) : item.lanes;
		const lanes = went.length ? went : item.lanes;
		return [
			item.block && <Step key={item.block.id} {...p} block={item.block} />,
			// biome-ignore lint/suspicious/noArrayIndexKey: a fork has no id of its own, and its place is it
			<li key={`fork ${index}`} className="flow-fork">
				{lanes.map((lane, at) => (
					// biome-ignore lint/suspicious/noArrayIndexKey: the lanes of a decision keep their order
					<div key={at}>
						{lane.label && <div className="m flow-lane cut">{lane.label}</div>}
						<ol className="flow">
							<Steps {...p} items={lane.items} />
						</ol>
					</div>
				))}
			</li>,
		];
	});
}

function Step({ block, ...p }: Props & { block: Block }) {
	const { play } = p;
	const record = play?.records.get(block.id);
	const { look } = play && block.kind !== "start" ? lookAt(play, block.id, play.end) : { look: "idle" as Look };
	const open = p.openId === block.id;
	const start = block.kind === "start";
	const inside = block.steps;
	const within = !!inside?.some((step) => step.id === p.openId);
	const failed = record?.steps.find((step) => step.state === "failed");
	const sub = start ? t("começo") : look === "skip" ? t("não rodou") : block.kind === "wait" && look === "fail" ? t("venceu") : failed ? (failed.error ?? t("falhou")) : lineOf(record) || (inside ? inside.map((step) => step.name).join(", ") : block.kind === "decision" ? t("{count} saídas", { count: block.exits?.length ?? 2 }) : refOf(block));
	const right = look === "undone" ? t("desfeito") : look === "undo" ? t("desfazendo") : look === "run" ? t("agora") : record ? duration(record.endMs - record.startMs) : "";
	const color = look === "fail" ? "rtxt" : look === "undone" || look === "undo" ? "atxt" : look === "run" ? "gtxt" : "t3";
	const details = open ? p.opened(block) : null;
	const name = (start && [block.start?.word, block.start?.sub].filter(Boolean).join(" ")) || block.name;
	return (
		<li className={cx(CLASS[look], block.off && "s-off")}>
			<div className="bk">
				<button type="button" className="flow-step" aria-expanded={start ? undefined : open || within} disabled={start} onClick={() => p.onOpen(open || within ? null : block.id)}>
					<Tile icon={block.icon} />
					<span style={{ flex: 1, minWidth: 0 }}>
						<span className="cut">{name}</span>
						<span className="m cut">{sub}</span>
					</span>
					<span className="m" style={{ fontSize: 13, color: tone(color) }}>
						{block.off ? t("desligado") : right}
					</span>
				</button>
				{details && (
					<div className="flow-facts">
						{details.facts.map((fact) => (
							<div key={fact.label}>
								<span className="field-name">{fact.label}</span>
								<pre className="m sel">{fact.whole === undefined ? fact.text : typeof fact.whole === "string" ? fact.whole : JSON.stringify(fact.whole, null, 2)}</pre>
							</div>
						))}
					</div>
				)}
			</div>
			{(open || within) && inside && (
				<ol className="flow flow-inside">
					{inside.map((step) => (
						<Step key={step.id} {...p} block={step} />
					))}
				</ol>
			)}
		</li>
	);
}
