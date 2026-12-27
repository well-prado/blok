import type { IconName } from "@/ds";

/** The places of the sidebar. An area shows up here once its screens exist. */
export const AREAS = [
	{ name: "Mapa", icon: "map", to: "/map" },
	{ name: "Execuções", icon: "play", to: "/runs" },
	{ name: "Blocos", icon: "cube", to: "/blocks" },
	{ name: "Painéis", icon: "bars", to: "/panels" },
] as const satisfies { name: string; icon: IconName; to: string }[];
