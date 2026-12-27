import type { About } from "@/api/types";
import type { IconName } from "@/ds";
import { t } from "@/lib/lang";

/** The places of the sidebar. An area shows up here once its screens exist. */
export const AREAS = [
	{ name: t("Mapa"), icon: "map", to: "/map" },
	{ name: t("Execuções"), icon: "play", to: "/runs" },
	{ name: t("Filas"), icon: "stream", to: "/queues", also: ["/streams", "/schedules"] },
	{ name: t("Blocos"), icon: "cube", to: "/blocks" },
	{ name: t("Tabelas"), icon: "grid", to: "/tables" },
	{ name: t("Conexões"), icon: "plug", to: "/connections" },
	{ name: t("Painéis"), icon: "bars", to: "/panels" },
] as const satisfies { name: string; icon: IconName; to: string; also?: string[] }[];

/** What comes from the app's folder. */
const IN_THE_FOLDER = ["/blocks/templates", "/settings/addresses", "/settings/languages"];

/** Whether this Studio has the screens at `to`: the one inside a panel has no folder, and only what the panel and the release say of the rest. */
export function hasPlace(about: Pick<About, "ticketsFrom" | "shows"> | undefined, to: string) {
	if (!about?.ticketsFrom) return true;
	const hidden = [...IN_THE_FOLDER, ...(about.shows?.connections ? [] : ["/connections"]), ...(about.shows?.panels ? [] : ["/panels"])];
	return !hidden.some((place) => to === place || to.startsWith(`${place}/`));
}
