import type { LinkProps } from "@tanstack/react-router";
import type { Tone } from "@/ds";
import { count } from "@/lib/format";
import { split } from "@/lib/names";
import type { Notice } from "./api";

type To = Pick<LinkProps, "to" | "params" | "search">;

const COLOR: Record<Notice["level"], Tone> = { problem: "red", warning: "amber", news: "green" };

const name = (id: string | undefined) => (id ? split(id).name : "");
const many = (value: number, one: string, more: string) => `${count(value)} ${value === 1 ? one : more}`;

/** A connection's notice says its state in its id: `connection:asaas:expired:0`. */
const CONNECTION: Record<string, string> = {
	missing: "falta preencher",
	not_connected: "falta entrar",
	refused: "foi recusada",
	reconnect: "precisa entrar de novo",
	expired: "venceu",
	failing: "não renovou",
	expiring: "vence logo",
};

/** A notice in a few words, and where it is solved. One with no screen yet leads nowhere. */
export function say(notice: Notice): { text: string; color: Tone; link?: To } {
	const { to } = notice;
	const color = COLOR[notice.level];
	switch (notice.kind) {
		case "run_stuck": {
			const text = notice.count > 1 ? `${name(to.workflow)}: ${count(notice.count)} presas` : `${name(to.workflow)} ficou presa`;
			const link: To = notice.count > 1 ? { to: "/runs", search: { tab: "failed", workflow: to.workflow } } : { to: "/runs/$id", params: { id: to.run ?? "" } };
			return { text, color, link };
		}
		case "connection": {
			const state = notice.id.slice(`connection:${to.connection}:`.length).split(":")[0] ?? "";
			return { text: `${to.connection} ${CONNECTION[state] ?? "não funciona"}`, color, link: { to: "/connections", search: { open: to.connection } } };
		}
		case "queue_dead":
			return { text: `${to.queue}: ${many(notice.count, "morto", "mortos")}`, color, link: { to: "/queues/$name", params: { name: to.queue ?? "" }, search: {} } };
		case "stream_failing":
			return { text: `${to.group} parou em ${to.stream}`, color, link: { to: "/streams" } };
		case "schedule_late":
			return { text: `${name(to.workflow)} não começou na hora`, color, link: { to: "/schedules" } };
		case "certificate":
			return { text: `O certificado de ${to.edge} vence logo`, color, link: { to: "/settings/addresses" } };
		case "blok":
			return { text: `BLOK ${to.blok} saiu`, color, link: { to: "/settings", search: { upgrade: true } } };
		case "release":
			return { text: `Versão ${to.release} no ar`, color };
		case "not_reloaded":
			return { text: `${to.file ? to.file.slice(to.file.lastIndexOf("/") + 1) : "O último arquivo salvo"} tem um erro${to.line ? ` na linha ${to.line}` : ""}`, color };
		case "client_off":
			return { text: "As páginas do app não abriram", color };
		case "alert":
			// In the words of who wrote its rule.
			return { text: notice.title, color, link: { to: "/panels/alerts" } };
		default:
			return { text: notice.title, color };
	}
}
