import { type ReactNode, useRef } from "react";
import type { Block, Graph } from "@/canvas/graph";
import { type Play, lookAt } from "@/canvas/play";
import { Button, cx } from "@/ds";
import { duration } from "@/lib/format";
import { t } from "@/lib/lang";

interface Bar {
	start: number;
	end: number;
	back: string;
	lit: string;
}

interface Line {
	block: Block;
	bars: Bar[];
}

function linesOf(graph: Graph, play: Play): Line[] {
	const blocks = [...graph.blocks.values()].filter((block) => block.kind === "step" || block.kind === "wait");
	return blocks.flatMap((block): Line[] => {
		const track = play.tracks.get(block.id);
		if (!track || track.how === "passed") return [];
		const bad = track.how === "failed" || track.how === "interrupted";
		const bars: Bar[] = [{ start: track.start, end: track.end, back: bad ? "bRed" : block.kind === "wait" ? "bWait" : "bar", lit: bad ? "red" : track.how === "stopped" ? "port" : "green" }];
		if (track.undo) bars.push({ ...track.undo, back: track.undo.failed ? "bRed" : "bAmb", lit: track.undo.failed ? "red" : "amber" });
		return [{ block, bars }];
	});
}

export interface TimelineProps {
	graph: Graph;
	play: Play;
	at: number;
	playing: boolean;
	/** The number, the state and what to do with it. */
	children: ReactNode;
	strip?: ReactNode;
	onPlay: () => void;
	onSeek: (at: number) => void;
	hovered: string | null;
	onHover: (id: string | null) => void;
}

export function Timeline({ graph, play, at, playing, children, strip, onPlay, onSeek, hovered, onHover }: TimelineProps) {
	const track = useRef<HTMLDivElement>(null);
	const pull = useRef(false);
	const share = (moment: number) => `${(moment / play.span) * 100}%`;
	const seek = (x: number) => {
		const box = track.current?.getBoundingClientRect();
		if (box?.width) onSeek(Math.max(0, Math.min(play.end, ((x - box.left) / box.width) * play.span)));
	};
	const lines = linesOf(graph, play);
	// Two times too close to each other would be written one over the other.
	const ticks = play.ticks.filter((tick, index, all) => tick.at / play.span < 0.95 && (index === 0 || tick.at - (all[index - 1]?.at ?? 0) > play.span * 0.07));
	return (
		<section className="pan tl" aria-label={t("Linha do tempo")}>
			<div className="tl-top">
				<Button variant="primary" icon={playing ? "pause" : "play"} label={playing ? t("Parar o filme") : t("Ver de novo")} onClick={onPlay} style={{ width: 40, height: 40 }} />
				{children}
				{strip && <span className="tl-strip">{strip}</span>}
			</div>
			<div className="tl-rows scr" data-scroll>
				<div className="tl-names">
					{lines.map(({ block }) => {
						const { look } = lookAt(play, block.id, at);
						return (
							<div key={block.id} className={cx("tl-name cut", (hovered === block.id || look === "run" || look === "undo") && "act")} title={block.name}>
								{block.name}
							</div>
						);
					})}
				</div>
				<div
					ref={track}
					className="tl-track"
					onPointerDown={(event) => {
						if (event.button) return;
						pull.current = true;
						event.currentTarget.setPointerCapture(event.pointerId);
						seek(event.clientX);
					}}
					onPointerMove={(event) => pull.current && seek(event.clientX)}
					onPointerUp={() => {
						pull.current = false;
					}}
				>
					<div style={{ position: "relative", height: 28 }}>
						{ticks.map((tick) => (
							<span key={tick.at} className="m tl-tick" style={{ left: share(tick.at) }}>
								{tick.ms ? duration(tick.ms) : "0"}
							</span>
						))}
					</div>
					{lines.map(({ block, bars }) => (
						<div key={block.id} className={cx("tl-line", hovered === block.id && "act")} onPointerEnter={() => onHover(block.id)} onPointerLeave={() => onHover(null)}>
							{bars.map((bar) => (
								<span key={bar.lit + bar.start} className="tl-bar" style={{ left: share(bar.start), width: share(bar.end - bar.start), background: `var(--${bar.back})` }}>
									<span style={{ width: `${Math.max(0, Math.min(1, (at - bar.start) / (bar.end - bar.start || 1))) * 100}%`, background: `var(--${bar.lit})` }} />
								</span>
							))}
						</div>
					))}
					<span className="tl-head-line" style={{ left: share(at) }} />
					<span
						className="tl-head"
						role="slider"
						tabIndex={0}
						aria-label={t("Momento da execução")}
						aria-valuemin={0}
						aria-valuemax={100}
						aria-valuenow={Math.round((at / (play.end || 1)) * 100)}
						style={{ left: share(at) }}
						onKeyDown={(event) => {
							const step = { ArrowLeft: -0.25, ArrowRight: 0.25, Home: -play.end, End: play.end }[event.key];
							if (step === undefined) return;
							event.preventDefault();
							onSeek(Math.max(0, Math.min(play.end, at + step)));
						}}
					/>
				</div>
			</div>
		</section>
	);
}
