import { useCallback, useEffect, useRef, useState } from "react";
import type { Play } from "@/canvas/play";

/** A long run takes no longer to watch than this. */
const MOST_SECONDS = 14;

/** Where the film of a run stands. It opens at its last moment, and stays there while the run goes on. */
export function useFilm(play: Play | null, run: string | undefined) {
	const [at, setAt] = useState<number | null>(null);
	const [playing, setPlaying] = useState(false);
	const end = useRef(0);
	end.current = play?.end ?? 0;

	// biome-ignore lint/correctness/useExhaustiveDependencies: another run opens at its own end
	useEffect(() => {
		setAt(null);
		setPlaying(false);
	}, [run]);

	useEffect(() => {
		if (!playing) return;
		let frame = 0;
		let last = performance.now();
		const step = (time: number) => {
			const pass = Math.min(0.05, (time - last) / 1000) * Math.max(1, end.current / MOST_SECONDS);
			last = time;
			setAt((before) => {
				const next = (before ?? 0) + pass;
				return next < end.current ? next : null;
			});
			frame = requestAnimationFrame(step);
		};
		frame = requestAnimationFrame(step);
		return () => cancelAnimationFrame(frame);
	}, [playing]);
	// The film reached its end.
	useEffect(() => {
		if (at === null) setPlaying(false);
	}, [at]);

	const playFrom = useCallback((from: number) => {
		if (matchMedia("(prefers-reduced-motion: reduce)").matches) return setAt(null);
		setAt(from);
		setPlaying(true);
	}, []);
	const toggle = useCallback(() => {
		if (playing) setPlaying(false);
		else playFrom(at ?? 0);
	}, [playing, at, playFrom]);
	const seek = useCallback((to: number) => {
		setPlaying(false);
		setAt(to >= end.current ? null : to);
	}, []);
	return { at: play ? (at ?? play.end) : null, playing, playFrom, toggle, seek };
}
