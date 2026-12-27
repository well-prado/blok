import type { Edge, Language, Setting } from "./api";

const UNIT: Record<string, [one: string, more: string]> = { d: ["dia", "dias"], h: ["hora", "horas"], m: ["minuto", "minutos"], s: ["segundo", "segundos"] };

/** `30d` as a person says it. */
export function span(text: string): string {
	const [, amount, unit = ""] = /^(\d+)([dhms])$/.exec(text) ?? [];
	const words = UNIT[unit];
	return amount && words ? `${amount} ${Number(amount) === 1 ? words[0] : words[1]}` : text;
}

/** A setting's value in one line. */
export function valueOf({ key, value }: Pick<Setting, "key" | "value">): string {
	if (key === "observability.keepValues") return { all: "de todas", failures: "das que falharam", none: "de nenhuma" }[String(value)] ?? String(value);
	if (Array.isArray(value)) return value.length ? value.join(", ") : "nada";
	if (value == null) return key === "retention.traces" ? "o mesmo tempo" : "sem limite";
	if (value === "off") return "para sempre";
	if (typeof value === "object" && value && "running" in value) return `${span(String(value.running))} rodando`;
	return typeof value === "string" ? span(value) : JSON.stringify(value);
}

export interface Address {
	host: string;
	/** Where its requests go. */
	target: string;
	trouble: string | null;
	certificate: string;
	daysLeft: number | null;
	soon: boolean;
}

/** Whether a certificate for `*.example.com` or for the name itself is good for a host. */
export const covers = (name: string, host: string) => name === host || (name.startsWith("*.") && host.split(".").slice(1).join(".") === name.slice(2));

/** One line for each host the edge answers for. */
export function addressesOf(edge: Edge): Address[] {
	return (edge.routes ?? []).flatMap((route) =>
		route.hosts.map((host) => {
			const file = edge.certificates?.find((one) => one.hosts.some((name) => covers(name, host)));
			const bare = edge.uncoveredHosts?.includes(host) ?? false;
			const own = bare && !!edge.acme;
			const deaf = route.upstreams.length > 0 && route.upstreams.every((one) => one.reachable === false);
			return {
				host,
				target: route.upstreams.map((one) => one.address).join(", ") || `pasta ${route.static ?? ""}`,
				trouble: deaf ? "não responde" : own && edge.acme?.running === false ? "não emitiu" : bare && !own ? "sem certificado" : null,
				certificate: file ? "arquivo seu" : own ? "renova sozinho" : "nenhum",
				daysLeft: file?.daysLeft ?? null,
				soon: file?.expiresSoon ?? false,
			};
		}),
	);
}

/** The version found, and what is missing when the language cannot run here. */
export function languageOf(language: Language): { version: string; missing: Language["requirements"] } {
	const found = language.requirements.map((one) => one.outcome.version).filter(Boolean);
	return { version: found.join(", "), missing: language.requirements.filter((one) => one.outcome.status !== "installed") };
}

/** Names typed one after the other, with commas or lines between them. */
export const namesOf = (text: string) => [...new Set(text.split(/[\s,]+/).filter(Boolean))];
