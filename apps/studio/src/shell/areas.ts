import type { About } from "@/api/types";
import type { IconName } from "@/ds";

/** The places of the sidebar. An area shows up here once its screens exist. */
export const AREAS = [
	{ name: "Mapa", icon: "map", to: "/map" },
	{ name: "Execuções", icon: "play", to: "/runs" },
	{ name: "Filas", icon: "stream", to: "/queues", also: ["/streams", "/schedules"] },
	{ name: "Blocos", icon: "cube", to: "/blocks" },
	{ name: "Tabelas", icon: "grid", to: "/tables" },
	{ name: "Conexões", icon: "plug", to: "/connections" },
	{ name: "Painéis", icon: "bars", to: "/panels" },
] as const satisfies { name: string; icon: IconName; to: string; also?: string[] }[];

/** What only the app itself has: its connections, the numbers and lines on its disk, its folder. */
const IN_THE_APP = ["/connections", "/panels", "/blocks/templates", "/settings/addresses", "/settings/languages"];

/** Whether this Studio has the screens at `to`: the one inside a panel reads a project's database, and no more of it. */
export const hasPlace = (about: Pick<About, "ticketsFrom"> | undefined, to: string) => !about?.ticketsFrom || !IN_THE_APP.some((place) => to === place || to.startsWith(`${place}/`));
