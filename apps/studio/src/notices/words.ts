import type { LinkProps } from "@tanstack/react-router";
import type { Tone } from "@/ds";
import { count } from "@/lib/format";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import type { Notice } from "./api";

type To = Pick<LinkProps, "to" | "params" | "search">;

const COLOR: Record<Notice["level"], Tone> = { problem: "red", warning: "amber", news: "green" };

const name = (id: string | undefined) => (id ? split(id).name : "");
const many = (value: number, one: string, more: string) => `${count(value)} ${value === 1 ? one : more}`;

/** A connection's notice says its state in its id: `connection:asaas:expired:0`. */
const CONNECTION: Record<string, string> = {
	missing: t("falta preencher"),
	not_connected: t("falta entrar"),
	refused: t("foi recusada"),
	reconnect: t("precisa entrar de novo"),
	expired: t("venceu"),
	failing: t("não renovou"),
	expiring: t("vence logo"),
};

/** A notice in a few words, and where it is solved. One with no screen yet leads nowhere. */
export function say(notice: Notice): { text: string; color: Tone; link?: To } {
	const { to } = notice;
	const color = COLOR[notice.level];
	switch (notice.kind) {
		case "run_stuck": {
			const text = notice.count > 1 ? t("{name}: {count} presas", { name: name(to.workflow), count: count(notice.count) }) : t("{name} ficou presa", { name: name(to.workflow) });
			const link: To = notice.count > 1 ? { to: "/runs", search: { tab: "failed", workflow: to.workflow } } : { to: "/runs/$id", params: { id: to.run ?? "" } };
			return { text, color, link };
		}
		case "connection": {
			const state = notice.id.slice(`connection:${to.connection}:`.length).split(":")[0] ?? "";
			return { text: `${to.connection} ${CONNECTION[state] ?? t("não funciona")}`, color, link: { to: "/connections", search: { open: to.connection } } };
		}
		case "queue_dead":
			return { text: `${to.queue}: ${many(notice.count, t("morto"), t("mortos"))}`, color, link: { to: "/queues/$name", params: { name: to.queue ?? "" }, search: {} } };
		case "stream_failing":
			return { text: t("{group} parou em {stream}", { group: to.group, stream: to.stream }), color, link: { to: "/streams" } };
		case "schedule_late":
			return { text: t("{name} não começou na hora", { name: name(to.workflow) }), color, link: { to: "/schedules" } };
		case "certificate":
			return { text: t("O certificado de {edge} vence logo", { edge: to.edge }), color, link: { to: "/settings/addresses" } };
		case "blok":
			return { text: t("BLOK {blok} saiu", { blok: to.blok }), color, link: { to: "/settings", search: { upgrade: true } } };
		case "release":
			return { text: t("Versão {release} no ar", { release: to.release }), color };
		case "not_reloaded": {
				const file = to.file ? to.file.slice(to.file.lastIndexOf("/") + 1) : t("O último arquivo salvo");
				return { text: to.line ? t("{file} tem um erro na linha {line}", { file, line: to.line }) : t("{file} tem um erro", { file }), color };
		}
		case "client_off":
			return { text: t("As páginas do app não abriram"), color };
		case "alert":
			// In the words of who wrote its rule.
			return { text: notice.title, color, link: { to: "/panels/alerts" } };
		default:
			return { text: notice.title, color };
	}
}
