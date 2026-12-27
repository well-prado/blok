import { type CSSProperties, type ReactNode, memo } from "react";
import { Button, Code, Field, Icon, Mark, Tile, cx } from "@/ds";
import { left } from "@/lib/format";
import { t } from "@/lib/lang";
import { type Block, refOf } from "./graph";
import type { Look } from "./play";
import { MOST_CELLS, type Preview } from "./preview";
import { FACTS_WIDTH, type Opened, factsHeight } from "./sizes";

const ease = (part: number) => 1 - (1 - Math.max(0, Math.min(1, part))) ** 3;

/** `AL` of Ana Lima. */
function initials(name: string) {
	const words = name.trim().split(/\s+/);
	return ((words[0]?.[0] ?? "") + (words.length > 1 ? (words.at(-1)?.[0] ?? "") : "")).toUpperCase();
}

export interface WaitFace {
	/** Of the ring, from 0 to 1. */
	left: number;
	text: string;
}

export function waitFace(untilMs: number | null | undefined, startMs: number | undefined, now: number): WaitFace {
	if (!untilMs) return { left: 1, text: "" };
	const whole = untilMs - (startMs ?? now);
	return { left: whole > 0 ? Math.max(0, Math.min(1, (untilMs - now) / whole)) : 0, text: left(untilMs - now) };
}

function Ring({ part, color, children }: { part: number; color: string; children?: ReactNode }) {
	const around = 2 * Math.PI * 38;
	return (
		<div style={{ position: "relative", width: 104, height: 104, margin: "0 auto" }}>
			<svg aria-hidden="true" width={104} height={104} viewBox="0 0 104 104" style={{ transform: "rotate(-90deg)", fill: "none" }}>
				<circle cx={52} cy={52} r={38} strokeWidth={7} stroke="var(--card2)" />
				{part > 0 && <circle cx={52} cy={52} r={38} strokeWidth={7} strokeLinecap="round" strokeDasharray={`${around * part} ${around}`} stroke={color} />}
			</svg>
			<span className="m ring-text">{children}</span>
		</div>
	);
}

/** The block's result. It comes in with the run: `part` is how far the step is. */
export function PreviewView({ preview, look, part, wait }: { preview: Preview; look: Look; part: number; wait?: WaitFace }) {
	const seen = look === "idle" || look === "run" || look === "done" || look === "fail" || look === "undo";
	const shown = seen ? ease(part) : 0;
	const fade = { opacity: shown };
	switch (preview.kind) {
		case "person":
			return (
				<div className="pv-person">
					<span className="pv-face">
						<span style={fade}>{initials(preview.name)}</span>
					</span>
					<div style={{ ...fade, minWidth: 0 }}>
						<div className="cut" style={{ fontSize: 16, lineHeight: "22px", fontWeight: 500 }}>
							{preview.name}
						</div>
						<div className="cut" style={{ fontSize: 13, lineHeight: "18px", color: "var(--t3)" }}>
							{preview.sub}
						</div>
					</div>
				</div>
			);
		case "number":
			return (
				<div className="pv-number" style={fade}>
					<span className="m cut">{preview.value}</span>
					<span className="cut">{preview.unit}</span>
				</div>
			);
		case "http":
			return (
				<div style={fade}>
					<div className="m" style={{ fontSize: 32, lineHeight: "38px", fontWeight: 500 }}>
						{preview.status}
					</div>
					<div className="m cut" style={{ marginTop: 4, fontSize: 13, lineHeight: "18px", color: "var(--t3)" }}>
						{preview.sub}
					</div>
				</div>
			);
		case "rows":
			return (
				<div className="m" style={fade}>
					{preview.rows.map(([name, value], index) => (
						// biome-ignore lint/suspicious/noArrayIndexKey: rows of one value, never moved
						<div key={index} className="pv-row">
							<span className="cut">{name}</span>
							<span className="cut">{value}</span>
						</div>
					))}
				</div>
			);
		case "text":
			return (
				<div className="pv-text">
					<span>{seen ? preview.text.slice(0, Math.round(Math.min(160, preview.text.length) * (look === "run" ? part : shown))) : ""}</span>
				</div>
			);
		case "error":
			return (
				<div className="pv-error" style={fade}>
					{preview.text}
				</div>
			);
		case "image":
			return (
				<div className="pv-image">
					<img src={preview.src} alt="" style={fade} />
				</div>
			);
		case "each": {
			const cells = Math.min(preview.total, MOST_CELLS);
			const lit = Math.round((preview.done / (preview.total || 1)) * cells * (seen ? part : 0));
			const red = Math.ceil((preview.failed / (preview.total || 1)) * cells);
			return (
				<div>
					<div className="pv-cells">
						{Array.from({ length: cells }, (_, index) => {
							const color = index < lit ? "var(--green)" : look === "fail" && index < lit + red ? "var(--red)" : "var(--card2)";
							// biome-ignore lint/suspicious/noArrayIndexKey: a cell is its place
							return <span key={index} style={{ background: color }} />;
						})}
					</div>
					<div className="m" style={{ marginTop: 7, fontSize: 13, lineHeight: "18px", color: "var(--t2)" }}>
						{Math.round(preview.done * (seen ? part : 0))} {t("de")} {preview.total}
					</div>
				</div>
			);
		}
		case "flow": {
			const color = look === "done" ? "color-mix(in srgb, var(--green) 42%, var(--mb))" : look === "run" ? "var(--green)" : "var(--mb)";
			return (
				<div style={{ display: "flex", alignItems: "center", height: 34 }}>
					{Array.from({ length: preview.blocks }, (_, index) => (
						// biome-ignore lint/suspicious/noArrayIndexKey: a mark is its place
						<span key={index} style={{ width: 32, height: 24, borderRadius: 6, background: color, marginRight: 8 }} />
					))}
				</div>
			);
		}
		case "wait": {
			if (look === "done") return <Ring part={1} color="var(--green)">{t("chegou")}</Ring>;
			if (look === "fail") return <Ring part={1} color="var(--red)">{t("venceu")}</Ring>;
			if (look === "run") return <Ring part={wait?.text ? wait.left : 1} color="var(--green)">{wait?.text}</Ring>;
			return <Ring part={look === "idle" ? 0.82 : 0} color="var(--t3)" />;
		}
	}
}

const CLASS: Record<Look, string> = {
	idle: "",
	pend: "s-pend",
	skip: "s-skip",
	run: "s-run",
	done: "s-done",
	fail: "s-fail",
	undo: "s-undo",
	undone: "s-undone",
};

export interface StepLine {
	block: Block;
	look: Look;
	text: string;
}

/** What a block shows of a run. */
export interface Face {
	block: Block;
	preview: Preview | null;
	look: Look;
	part: number;
	/** At the right of the name: how long it took, or what went wrong. */
	note?: string;
}

export interface BlockProps extends Face {
	source?: boolean;
	hovered?: boolean;
	lines?: StepLine[];
	wait?: WaitFace;
	/** What it shows while open. */
	opened?: Opened;
	/** The step of a transaction that is open in its place. */
	inner?: Face;
	hasNext: boolean;
	/** A person is changing the workflow: what starts it opens too. */
	editing?: boolean;
	onToggle: (id: string | null) => void;
	onFact?: (index: number) => void;
	onHover: (id: string | null) => void;
}

const HEX = "M46 3.5a12 12 0 0 1 12 0l37 21.3a12 12 0 0 1 6 10.4v40.6a12 12 0 0 1-6 10.4l-37 21.3a12 12 0 0 1-12 0L9 86.2a12 12 0 0 1-6-10.4V35.2a12 12 0 0 1 6-10.4z";

function StartView({ block }: { block: Block }) {
	const start = block.start;
	return (
		<>
			{start?.shape === "clock" && (
				<svg className="start-line" aria-hidden="true" width={104} height={104} viewBox="0 0 104 104">
					<circle cx={52} cy={52} r={44} strokeWidth={10} />
					<path d="M52 30v24l15 9" strokeWidth={8} />
				</svg>
			)}
			{start?.shape === "bars" && [0, 1, 2].map((index) => <span key={index} className="start-bar" style={{ top: 5 + index * 34 }} />)}
			{start?.shape === "hex" && (
				<>
					<svg aria-hidden="true" width={104} height={124} viewBox="0 0 104 124" style={{ position: "absolute", left: 0, top: 0, overflow: "visible" }}>
						<path style={{ fill: "var(--start-edge)" }} d={HEX} transform="translate(0 5)" />
						<path style={{ fill: "var(--start)" }} d={HEX} />
					</svg>
					<div className="m start-word">{start.icon ? <Icon name={start.icon} size={34} /> : start.word}</div>
				</>
			)}
			{start?.sub && <div className="m start-sub">{start.sub}</div>}
			<span className="pt lit" style={{ right: -6, top: "calc(50% - 6px)" }} />
		</>
	);
}

function Ports({ look, hasNext, first }: { look: Look; hasNext: boolean; first?: boolean }) {
	const middle: CSSProperties = { top: "calc(50% - 6px)" };
	const came = look === "run" || look === "done" || look === "fail";
	return (
		<>
			{!first && <span aria-hidden="true" className={cx("pt", came && "lit")} style={{ ...middle, left: -6 }} />}
			{hasNext && <span aria-hidden="true" className={cx("pt", look === "done" && "lit")} style={{ ...middle, right: -6 }} />}
		</>
	);
}

function Head({ block, note, look, open }: { block: Block; note?: string; look: Look; open?: boolean }) {
	const color = look === "fail" ? "var(--rtxt)" : look === "undone" || look === "undo" ? "var(--atxt)" : look === "run" ? "var(--gtxt)" : "var(--t3)";
	return (
		<div className="node-top">
			<Tile icon={block.icon} />
			<div style={{ minWidth: 0, flex: 1 }}>
				<div className="node-name">
					<span className="cut" title={block.name}>
						{block.name}
					</span>
					{note && (
						<span className="m node-note" style={{ color }}>
							{note}
						</span>
					)}
				</div>
				<div className="m node-ref cut">{open ? block.ref : refOf(block)}</div>
			</div>
		</div>
	);
}

function OpenView(p: BlockProps & { opened: Opened }) {
	const { opened } = p;
	const whole = opened.facts[opened.shown ?? -1];
	if (opened.form?.whole) {
		return (
			<div className="bk open-block open-whole">
				<div style={{ display: "flex", gap: 10 }}>
					<div style={{ flex: 1, minWidth: 0 }}>
						<Head {...p} open />
					</div>
					<Button compact icon="x" label={t("Fechar")} onClick={() => p.onToggle(null)} />
				</div>
				{opened.form.body}
			</div>
		);
	}
	return (
		<div className="bk open-block">
			<div style={{ flex: 1, minWidth: 0 }}>
				<Head {...p} open />
				{p.block.exits && (
					<div className="m exits">
						{p.block.exits.map((exit, index) => (
							// biome-ignore lint/suspicious/noArrayIndexKey: two ways out may read the same
							<span key={index}>
								<Mark color={index === 0 ? "green" : "port"} size={8} />
								<span className="cut" title={`${exit.on}: ${exit.to}`}>
									{exit.on}, {exit.to}
								</span>
							</span>
						))}
					</div>
				)}
				{p.preview && (
					<div style={{ marginTop: 14 }}>
						<PreviewView preview={p.preview} look={p.look} part={p.part} wait={p.wait} />
					</div>
				)}
			</div>
			{opened.form ? (
				<div className="facts" style={{ width: opened.form.w }}>
					<div style={{ display: "flex", justifyContent: "flex-end", height: 32 }}>
						<Button compact icon="x" label={t("Fechar")} onClick={() => p.onToggle(null)} />
					</div>
					{opened.form.body}
				</div>
			) : (
			<div className="facts" style={{ width: whole?.whole === undefined ? FACTS_WIDTH : FACTS_WIDTH + 84 }}>
				<div style={{ display: "flex", justifyContent: "flex-end", height: 32 }}>
					<Button compact icon="x" label={t("Fechar")} onClick={() => p.onToggle(null)} />
				</div>
				<div className="facts-list scr" data-scroll style={{ maxHeight: factsHeight(opened.facts.length) }}>
					{opened.facts.map((fact, index) => (
						<Field key={fact.label} label={fact.label} fromData={fact.fromData} onClick={fact.whole === undefined ? undefined : () => p.onFact?.(index)}>
							{fact.text}
						</Field>
					))}
				</div>
				{whole?.whole !== undefined && (
					<div className="whole sel">
						<Code lines={(JSON.stringify(whole.whole, null, 2) ?? "").split("\n").slice(0, 2000).map((text) => ({ text }))} />
					</div>
				)}
				{opened.action && (
					<Button variant="secondary" icon={opened.action.icon} onClick={opened.action.run} style={{ marginTop: 8 }}>
						{opened.action.text}
					</Button>
				)}
			</div>
			)}
		</div>
	);
}

function DecisionView({ block }: { block: Block }) {
	return (
		<>
			<div className="bk decision" />
			<span className="tile decision-icon">
				<Icon name="branch" size={24} />
			</span>
			<div className="m cap" style={{ left: "50%", transform: "translateX(-50%)", maxWidth: 200 }}>
				<div className="cut">{block.name}</div>
			</div>
		</>
	);
}

const LINE_CLASS: Partial<Record<Look, string>> = { run: "r", undo: "u", undone: "u", done: "d", fail: "f" };

function TransactionView(p: BlockProps) {
	const { block, lines = [], look, hasNext, inner, opened } = p;
	return (
		<>
			<div className="cap" style={{ left: 0, maxWidth: 212 }}>
				<div className="cut">{block.name === t("transação") ? block.name : t("transação {name}", { name: block.name })}</div>
			</div>
			<div className="tray">
				{inner && opened && <OpenView {...p} {...inner} opened={opened} />}
				{(inner ? [] : lines).map((line) => (
					<button
						key={line.block.id}
						data-block={p.editing ? line.block.id : undefined}
						type="button"
						aria-label={t("Abrir {name}", { name: line.block.name })}
						className={cx("bk kd", LINE_CLASS[line.look])}
						onClick={() => p.onToggle(line.block.id)}
						onPointerEnter={() => p.onHover(line.block.id)}
						onPointerLeave={() => p.onHover(null)}
					>
						<Tile icon={line.block.icon} />
						<div style={{ minWidth: 0 }}>
							<div className="cut" style={{ fontSize: 15, lineHeight: "19px", fontWeight: 500 }}>
								{line.block.name}
							</div>
							<div className="m node-ref cut">{line.block.ref}</div>
							{line.text && (
								<div className="m cut" style={{ marginTop: 4, fontSize: 14, lineHeight: "18px", opacity: line.look === "pend" || line.look === "skip" ? 0 : 1 }}>
									{line.look === "undone" ? t("desfeito") : line.text}
								</div>
							)}
						</div>
					</button>
				))}
			</div>
			<Ports look={look} hasNext={hasNext} />
		</>
	);
}

export const BlockView = memo(function BlockView(p: BlockProps) {
	const { block, look } = p;
	const opens = block.kind !== "transaction" && block.kind !== "new" && (block.kind !== "start" || !!p.editing);
	const names = cx("node-in", CLASS[look], p.source && "src", p.hovered && "hv", block.off && "s-off", p.opened && "op");
	const face = () => {
		if (block.kind === "new") {
			return (
				<>
					{p.opened?.form?.body}
					<span aria-hidden="true" className="pt lit" style={{ left: -6, top: 32 }} />
				</>
			);
		}
		if (block.kind === "start" && !p.opened) return <StartView block={block} />;
		if (block.kind === "transaction") return <TransactionView {...p} />;
		if (p.opened) {
			return (
				<>
					<OpenView {...p} opened={p.opened} />
					<Ports look={look} hasNext={p.hasNext} first={block.kind === "start"} />
				</>
			);
		}
		if (block.kind === "decision") return <DecisionView block={block} />;
		return (
			<>
				{block.when && (
					<div className="m cap" style={{ left: 0, maxWidth: 220 }}>
						<div className="cut">{t("se")} {block.when}</div>
					</div>
				)}
				<div className="bk" style={{ padding: 14 }}>
					<Head block={block} look={look} note={block.off ? t("desligado") : p.note} />
					{p.preview && (
						<div style={{ marginTop: 14 }}>
							<PreviewView preview={p.preview} look={look} part={p.part} wait={p.wait} />
						</div>
					)}
				</div>
				<Ports look={look} hasNext={p.hasNext} />
			</>
		);
	};
	if (!opens || p.opened) {
		return (
			<div className={names} role="group" aria-label={block.name} onPointerDown={p.opened ? (event) => event.stopPropagation() : undefined}>
				{face()}
			</div>
		);
	}
	return (
		<div
			className={cx(names, "n")}
			role="button"
			tabIndex={0}
			aria-label={t("Abrir {name}", { name: block.name })}
			onPointerEnter={() => p.onHover(block.id)}
			onPointerLeave={() => p.onHover(null)}
			onClick={() => p.onToggle(block.id)}
			onKeyDown={(event) => {
				if (event.key !== "Enter" && event.key !== " ") return;
				event.preventDefault();
				p.onToggle(block.id);
			}}
		>
			{face()}
		</div>
	);
});

