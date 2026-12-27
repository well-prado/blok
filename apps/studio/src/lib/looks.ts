import { useSyncExternalStore } from "react";
import { read, useStored } from "./stored";

export type Theme = "dark" | "light";
export type ThemeChoice = Theme | "system";

const LIGHT = matchMedia("(prefers-color-scheme: light)");
const STILL = matchMedia("(prefers-reduced-motion: reduce)");

const chosenTheme = () => read<ThemeChoice>("blok-studio:theme", "dark");
const themeOf = (choice: ThemeChoice): Theme => (choice === "system" ? (LIGHT.matches ? "light" : "dark") : choice);

/** Nothing moves by itself: the person asked the system for it, or the Studio. */
export const isStill = () => STILL.matches || !read("blok-studio:motion", true);

/** Puts what this browser remembers on the page. */
export function applyLooks() {
	const page = document.documentElement;
	page.dataset.theme = themeOf(chosenTheme());
	page.toggleAttribute("data-still", isStill());
}

const hearSystem = (tell: () => void) => {
	const heard = () => {
		applyLooks();
		tell();
	};
	LIGHT.addEventListener("change", heard);
	return () => LIGHT.removeEventListener("change", heard);
};

/** The theme on the page, what was chosen, and the way to choose. */
export function useTheme(): [Theme, (choice: ThemeChoice) => void, ThemeChoice] {
	const [choice, setChoice] = useStored<ThemeChoice>("theme", "dark");
	const theme = useSyncExternalStore(hearSystem, () => themeOf(choice));
	const choose = (next: ThemeChoice) => {
		setChoice(next);
		applyLooks();
	};
	return [theme, choose, choice];
}

export function useMotion(): [boolean, (on: boolean) => void] {
	const [on, setOn] = useStored<boolean>("motion", true);
	return [
		on,
		(next) => {
			setOn(next);
			applyLooks();
		},
	];
}
