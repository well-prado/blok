import type { TriggerView } from "@/api/types";
import type { IconName } from "@/ds";

/** The silhouette of what starts a workflow: a request, a clock or a queue. */
export type StartShape = "hex" | "clock" | "bars";

export interface StartLook {
	shape: StartShape;
	/** What stands inside the hexagon: a method, or an icon. */
	word?: string;
	icon?: IconName;
	/** Below it: a path, a queue, a time. */
	sub: string;
	/** A word for lists. */
	short: string;
}

const METHODS = /^(\w+)\s+(.*)$/;

export function lookOf(trigger: TriggerView | undefined): StartLook {
	const of = Array.isArray(trigger?.of) ? trigger.of.join(", ") : typeof trigger?.of === "string" ? trigger.of : "";
	switch (trigger?.kind) {
		case "http": {
			const [, word = "HTTP", sub = of] = METHODS.exec(of) ?? [];
			return { shape: "hex", word, sub, short: word };
		}
		case "cron":
			return { shape: "clock", sub: schedule(of), short: schedule(of) };
		case "queue":
			return { shape: "bars", sub: of, short: "fila" };
		case "stream":
			return { shape: "hex", icon: "stream", sub: of, short: "stream" };
		case "channel":
			return { shape: "hex", icon: "bell", sub: of, short: "canal" };
		case "mcp":
			return { shape: "hex", icon: "tool", sub: of, short: "ferramenta" };
		case "runs":
			return { shape: "hex", icon: "warn", sub: of || "falhas", short: "falhas" };
		case undefined:
			return { shape: "hex", icon: "flow", sub: "", short: "chamado" };
		default:
			return { shape: "hex", icon: "bolt", sub: of, short: trigger?.kind ?? "" };
	}
}

export const letterOf = (shape: StartShape) => ({ hex: "h", clock: "c", bars: "q" })[shape];

const PLAIN = /^(?:\*|\*\/\d+|\d+)$/;

/** The common cron lines in words; the others as they are. */
export function schedule(cron: string): string {
	const fields = cron.trim().split(/\s+/);
	const [minute = "", hour = "", day = "", month = "", week = ""] = fields;
	if (fields.length !== 5 || day !== "*" || month !== "*" || week !== "*" || !PLAIN.test(minute) || !PLAIN.test(hour)) return cron;
	if (hour === "*") {
		if (minute === "*") return "cada minuto";
		if (minute.startsWith("*/")) return `cada ${minute.slice(2)} min`;
		return minute === "0" ? "cada hora" : `cada hora, aos ${minute}`;
	}
	if (minute.startsWith("*")) return cron;
	if (hour.startsWith("*/")) return minute === "0" ? `cada ${hour.slice(2)} h` : cron;
	return `${hour}:${minute.padStart(2, "0")}`;
}
