import { t } from "@/lib/lang";

export interface BoardSearch {
	board?: string;
	/** Minutes back from now. */
	last?: number;
	/** The variables of the panel that were changed. */
	pick?: Record<string, string>;
	edit?: true;
}

export interface LogSearch {
	q?: string;
	bad?: true;
	live?: true;
	last?: number;
}

/** The ranges of time, in minutes. */
export const RANGES = [
	{ value: "15", text: "15 min" },
	{ value: "60", text: "1 h" },
	{ value: "360", text: "6 h" },
	{ value: "1440", text: "24 h" },
	{ value: "10080", text: t("7 dias") },
	{ value: "43200", text: t("30 dias") },
];

const text = (value: unknown) => (typeof value === "string" && value ? value : typeof value === "number" ? String(value) : undefined);
const range = (value: unknown) => (RANGES.some((one) => one.value === String(value)) ? Number(value) : undefined);

export function readBoardSearch(raw: Record<string, unknown>): BoardSearch {
	const pick = raw.pick && typeof raw.pick === "object" ? Object.entries(raw.pick).filter((one): one is [string, string] => typeof one[1] === "string") : [];
	return { board: text(raw.board), last: range(raw.last), pick: pick.length ? Object.fromEntries(pick) : undefined, edit: raw.edit === true || undefined };
}

export const readLogSearch = (raw: Record<string, unknown>): LogSearch => ({ q: text(raw.q), bad: raw.bad === true || undefined, live: raw.live === true || undefined, last: range(raw.last) });
