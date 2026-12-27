import type { MoveTo } from "./api";

export type Where = "earliest" | "time" | "offset" | "latest";

/** The place a person chose, or nothing while it is not one. */
export function moveTo(where: Where, time: string, offset: string, partition: number): MoveTo | null {
	if (where === "time") return Number.isNaN(Date.parse(time)) ? null : { to: { time: new Date(time).toISOString() } };
	if (where === "offset") return /^\d+$/.test(offset) ? { to: { offset: Number(offset) }, partition } : null;
	return { to: where };
}
