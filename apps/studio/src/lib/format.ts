import { LOCALE, t } from "./lang";

const NUMBER = new Intl.NumberFormat(LOCALE);
const ONE = new Intl.NumberFormat(LOCALE, { maximumFractionDigits: 1 });
const DAY = new Intl.DateTimeFormat(LOCALE, { day: "numeric", month: "short" });
const CLOCK = new Intl.DateTimeFormat(LOCALE, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit", second: "2-digit" });

const SECOND = 1000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
const DAY_MS = 24 * HOUR;

export const count = (value: number) => NUMBER.format(value);

/** How long: `41 ms`, `1,2 s`, `2 min 15 s`, `3 h`, `2 dias`. */
export function duration(ms: number): string {
	if (ms < 1) return "< 1 ms";
	if (ms < 999.5) return `${Math.round(ms)} ms`;
	if (ms < 10 * SECOND) return `${ONE.format(ms / SECOND)} s`;
	if (ms < MINUTE) return `${Math.round(ms / SECOND)} s`;
	if (ms < HOUR) return two(ms, MINUTE, "min", SECOND, "s");
	if (ms < DAY_MS) return two(ms, HOUR, "h", MINUTE, "min");
	const days = Math.round(ms / DAY_MS);
	return days === 1 ? t("1 dia") : t("{days} dias", { days });
}

function two(ms: number, big: number, bigName: string, small: number, smallName: string) {
	const whole = Math.floor(ms / big);
	const rest = Math.floor((ms % big) / small);
	return rest ? `${whole} ${bigName} ${rest} ${smallName}` : `${whole} ${bigName}`;
}

/** How long ago, short: `agora`, `12 min`, `3 h`, `23 dez`. */
export function ago(at: number, now = Date.now()): string {
	const ms = now - at;
	if (ms < 10 * SECOND) return t("agora");
	if (ms < MINUTE) return `${Math.floor(ms / SECOND)} s`;
	if (ms < HOUR) return `${Math.floor(ms / MINUTE)} min`;
	if (ms < DAY_MS) return `${Math.floor(ms / HOUR)} h`;
	return day(at);
}

/** `23 dez`. */
export const day = (at: number) => DAY.format(at).replace(" de ", " ").replace(".", "");

export const moment = (at: number) => CLOCK.format(at);

/** What is left of a wait: `18:00`, `2 h`, `3 dias`. */
export function left(ms: number): string {
	if (ms >= HOUR) return ms >= 2 * DAY_MS ? duration(ms) : `${Math.ceil(ms / HOUR)} h`;
	const seconds = Math.max(0, Math.ceil(ms / SECOND));
	return `${String(Math.floor(seconds / 60)).padStart(2, "0")}:${String(seconds % 60).padStart(2, "0")}`;
}

/** What the app puts in the place of a value it hides. */
export const REDACTED = "[REDACTED]";

/** A value in one line. */
export function brief(value: unknown): string {
	if (value === REDACTED) return t("escondido");
	if (typeof value === "string") return value;
	if (typeof value === "number") return NUMBER.format(value);
	if (value == null) return t("vazio");
	if (Array.isArray(value)) return value.length === 1 ? "1 item" : t("{count} itens", { count: count(value.length) });
	if (typeof value === "object") {
		const parts = Object.entries(value).map(([key, one]) => `${key}: ${typeof one === "object" && one ? "…" : JSON.stringify(one)}`);
		return parts.length ? `{ ${parts.join(", ")} }` : "{ }";
	}
	return String(value);
}

/** `pedidos` as a folder's title. */
export const title = (name: string) => name.charAt(0).toUpperCase() + name.slice(1);
