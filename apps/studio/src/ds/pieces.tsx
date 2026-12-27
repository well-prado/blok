import { Link, type LinkProps } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Tile, type Tone, tone } from "./basics";
import type { IconName } from "./icons";
import "./pieces.css";

/** A block that fits into others by its port: a connection, a service, a node to pick. */
export function Cap(p: { icon: IconName; name: string; sub: ReactNode; port?: Tone; trouble?: boolean; right?: ReactNode; about?: string } & ({ onClick: () => void; link?: undefined } | { link: Pick<LinkProps, "to" | "params" | "search">; onClick?: undefined })) {
	const inside = (
		<>
			<span className="bk cap-in">
				<Tile icon={p.icon} />
				<span className="cap-words">
					<span className="cut">{p.name}</span>
					<span className="m cut" style={{ color: p.trouble ? "var(--rtxt)" : undefined }}>
						{p.sub}
					</span>
				</span>
				{p.right}
			</span>
			<span className="cap-port" style={{ background: tone(p.port ?? "port") }} />
		</>
	);
	return p.link ? (
		<Link {...p.link} className="fit cap-box" title={p.about}>
			{inside}
		</Link>
	) : (
		<button type="button" className="fit cap-box" title={p.about} onClick={p.onClick}>
			{inside}
		</button>
	);
}

export function CapGrid({ children, min = 250, label }: { children: ReactNode; min?: number; label?: string }) {
	return (
		<section aria-label={label} className="cap-grid" style={{ gridTemplateColumns: `repeat(auto-fill, minmax(min(100%, ${min}px), 1fr))` }}>
			{children}
		</section>
	);
}

export interface Pile {
	color: Tone;
	many: number;
}

/** How many pieces each pile gets when all of them do not fit: its share, and never none. */
export function share(piles: Pile[], room: number): number[] {
	const all = piles.reduce((sum, pile) => sum + pile.many, 0);
	if (all <= room) return piles.map((pile) => pile.many);
	const counts = piles.map((pile) => (pile.many ? Math.max(1, Math.floor((pile.many / all) * room)) : 0));
	const over = counts.reduce((sum, many) => sum + many, 0) - room;
	const biggest = counts.indexOf(Math.max(...counts));
	return counts.map((many, index) => (index === biggest ? many - over : many));
}

/** What a queue holds, one piece for each message while they fit. */
export function Pieces({ piles, room = 44 }: { piles: Pile[]; room?: number }) {
	const counts = share(piles, room);
	return (
		<div aria-hidden="true" className="pieces">
			{piles.flatMap((pile, at) =>
				Array.from({ length: counts[at] ?? 0 }, (_, index) => (
					// biome-ignore lint/suspicious/noArrayIndexKey: a piece is its place
					<span key={`${pile.color}${index}`} className={pile.color === "mb" ? "mb" : undefined} style={{ background: tone(pile.color) }} />
				)),
			)}
		</div>
	);
}

/** How far along something is, in percent. */
export function Progress({ percent, color = "green", label }: { percent: number; color?: Tone; label: string }) {
	return (
		<span role="meter" aria-label={label} aria-valuenow={Math.round(percent)} aria-valuemin={0} aria-valuemax={100} className="progress">
			<span style={{ width: `${percent}%`, background: tone(color) }} />
		</span>
	);
}

export interface DayMark {
	key: string;
	/** In percent of the day. */
	at: number;
	color: Tone;
	title: string;
	link?: Pick<LinkProps, "to" | "params" | "search">;
}

/** The hours of a day in one line. What happens too often for a mark each is a band, green up to `now`. */
export function DayLine({ marks, now, band }: { marks: DayMark[]; now: number; band?: boolean }) {
	return (
		<span className="day">
			{band ? (
				<>
					<span className="day-band" style={{ left: 0, right: 0, background: "var(--port)" }} />
					<span className="day-band" style={{ left: 0, width: `${now}%`, background: "var(--green)" }} />
				</>
			) : (
				<span className="day-wire" />
			)}
			{marks.map((mark) => {
				const shared = { title: mark.title, className: "day-mark", style: { left: `${mark.at}%`, borderColor: tone(mark.color) } };
				return mark.link ? <Link key={mark.key} {...mark.link} {...shared} aria-label={mark.title} /> : <span key={mark.key} {...shared} />;
			})}
		</span>
	);
}
