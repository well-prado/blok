import { useEffect, useState } from "react";

/** The time now, told again each `every` ms; `null` stops the clock. */
export function useNow(every: number | null): number {
	const [now, setNow] = useState(Date.now);
	useEffect(() => {
		if (every == null) return;
		setNow(Date.now());
		const clock = setInterval(() => setNow(Date.now()), every);
		return () => clearInterval(clock);
	}, [every]);
	return now;
}
