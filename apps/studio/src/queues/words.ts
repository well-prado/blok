import type { Tone } from "@/ds";
import { brief, count } from "@/lib/format";
import type { DeadLetter, StreamGroup } from "./api";

/** Whether somebody named it. BLOK's own ids say nothing to a person. */
export const hasName = ({ id }: Pick<DeadLetter, "id">) => !/(^|:)(run_|job_|cron:|stream:)|^[0-9a-f-]{32,36}$/.test(id);

/** What a job is called: its name, else what it carries. */
export const jobName = (letter: Pick<DeadLetter, "id" | "payload">) => (hasName(letter) ? letter.id : brief(letter.payload));

/** `3 mortos`. */
export const deadWords = (many: number) => (many === 1 ? "1 morto" : `${count(many)} mortos`);

const PERCENT = 100;

/** How far a group read, and how it goes. */
export function progressOf({ lag, partitions }: StreamGroup): { offset: number; percent: number; word: string; color: Tone; why?: string; runId?: string } {
	const offset = partitions.reduce((sum, part) => sum + part.nextOffset, 0);
	const head = partitions.reduce((sum, part) => sum + part.head, 0);
	const percent = head ? Math.min(PERCENT, (offset / head) * PERCENT) : PERCENT;
	const stopped = partitions.find((part) => part.error);
	if (stopped) return { offset, percent, word: "parado", color: "red", why: stopped.error?.message ?? stopped.error?.code, runId: stopped.runId ?? undefined };
	if (lag > 0 && !partitions.some((part) => part.worker)) return { offset, percent, word: "sem worker", color: "red" };
	return { offset, percent, word: lag ? `${count(lag)} atrás` : "em dia", color: "green" };
}
