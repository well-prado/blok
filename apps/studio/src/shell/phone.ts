import { createContext, use, useSyncExternalStore } from "react";
import { type Theme, useTheme as useLooks } from "@/lib/looks";

function useMedia(media: MediaQueryList) {
	return useSyncExternalStore(
		(tell) => {
			media.addEventListener("change", tell);
			return () => media.removeEventListener("change", tell);
		},
		() => media.matches,
	);
}

const NARROW = matchMedia("(max-width: 760px)");
const PHONE = matchMedia("(max-width: 640px)");

/** A window with no room for the whole sidebar. */
export const useNarrow = () => useMedia(NARROW);
/** To look and to act: lists in the place of canvases, and nothing to edit. */
export const usePhone = () => useMedia(PHONE);

/** Opens the sidebar over the page of a phone. */
export const Drawer = createContext<() => void>(() => {});
export const useDrawer = () => use(Drawer);

export function useTheme(): { theme: Theme; turn: () => void } {
	const [theme, choose] = useLooks();
	return { theme, turn: () => choose(theme === "dark" ? "light" : "dark") };
}
