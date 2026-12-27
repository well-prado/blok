import type { RunRow } from "@/api/types";
import { LOOK, WORD } from "@/canvas/silhouette";
import type { DayMark, Tone } from "@/ds";
import { LOCALE, t } from "@/lib/lang";
import type { Schedule } from "./api";

export const DAY = 24 * 60 * 60 * 1000;
/** Below this a mark for each time would touch the next one. */
const CLOSE = 25 * 60 * 1000;

export function midnight(now: number): number {
	const day = new Date(now);
	day.setHours(0, 0, 0, 0);
	return day.getTime();
}

/** Whether the clock strikes too often to draw each time. */
export const isBand = ({ next }: Schedule) => next.length > 1 && (next[1]?.unixMs ?? 0) - (next[0]?.unixMs ?? 0) < CLOSE;

/** The city of a clock that is not at this browser's hour: its words tell another time than its marks. */
export function elsewhere({ next, timezone }: Schedule): string | undefined {
	const first = next[0];
	if (!first) return undefined;
	const [, sign, hours, minutes] = /([+-])(\d\d):(\d\d)$/.exec(first.at) ?? [];
	const there = sign ? (sign === "-" ? -1 : 1) * (Number(hours) * 60 + Number(minutes)) : 0;
	if (there === -new Date(first.unixMs).getTimezoneOffset()) return undefined;
	return timezone.split("/").pop()?.replaceAll("_", " ");
}

const CLOCK = new Intl.DateTimeFormat(LOCALE, { hour: "2-digit", minute: "2-digit" });
export const clock = (at: number) => CLOCK.format(at);

const COLOR: Partial<Record<string, Tone>> = { ok: "green", run: "green", wait: "green", retry: "red", fail: "red", stuck: "red", undone: "amber" };
const words = { ok: t("concluída"), run: t("rodando"), wait: t("esperando"), retry: t("tentando"), undone: t("desfeita"), fail: t("falhou"), stuck: t("presa"), off: t("parada") };

/** The marks of today: the runs that were, the one that is late, and the times to come. */
export function marksOf(schedule: Schedule, runs: RunRow[], from: number): DayMark[] {
	const place = (at: number) => ((at - from) / DAY) * 100;
	const today = (at: number) => at >= from && at < from + DAY;
	const band = isBand(schedule);
	const been = runs
		.filter((run) => today(run.startedAtMs) && (!band || ["fail", "stuck"].includes(LOOK[run.status])))
		.map((run): DayMark => {
			const look = LOOK[run.status];
			return {
				key: run.id,
				at: place(run.startedAtMs),
				color: COLOR[look] ?? "port",
				title: `${clock(run.startedAtMs)}, ${(WORD[run.status] ?? words[look]).toLowerCase()}`,
				link: { to: "/w/$", params: { _splat: run.workflow }, search: { view: "runs", run: run.id } },
			};
		});
	const late = schedule.late && today(schedule.late.unixMs) ? [{ key: "late", at: place(schedule.late.unixMs), color: "red" as Tone, title: t("{time}, não rodou", { time: clock(schedule.late.unixMs) }) }] : [];
	const next = band ? [] : schedule.next.filter((one) => today(one.unixMs)).map((one): DayMark => ({ key: String(one.unixMs), at: place(one.unixMs), color: "port", title: clock(one.unixMs) }));
	return [...been, ...late, ...next];
}
