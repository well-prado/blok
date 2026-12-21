import type { QueueSummary } from "@/lib/api";
import { truncate } from "@/lib/formatters";

/** What the Queues page's rate column shows: runs per minute over the window, or a dash. */
export function formatRate(rate: QueueSummary["rate"]): string {
	if (!rate) return "—";
	if (rate.perMinute === 0) return "0/min";
	return rate.perMinute < 1 ? `${rate.perMinute.toFixed(2)}/min` : `${rate.perMinute.toFixed(1)}/min`;
}

/** One line of a dead letter's payload, for the table. */
export function payloadPreview(payload: unknown, max = 80): string {
	if (payload === undefined || payload === null) return "—";
	const text = typeof payload === "string" ? payload : JSON.stringify(payload);
	return truncate(text, max);
}
