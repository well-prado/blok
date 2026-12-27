import type { IconName } from "@/ds";

/** The places of the sidebar. An area shows up here once its screens exist. */
export const AREAS = [
	{ name: "Mapa", icon: "map", to: "/map" },
	{ name: "Execuções", icon: "play", to: "/runs" },
	{ name: "Filas", icon: "stream", to: "/queues", also: ["/streams", "/schedules"] },
	{ name: "Conexões", icon: "plug", to: "/connections" },
] as const satisfies { name: string; icon: IconName; to: string; also?: string[] }[];
