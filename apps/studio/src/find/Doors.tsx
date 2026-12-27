import { useRouterState } from "@tanstack/react-router";
import { type ReactNode, createContext, useCallback, useContext, useEffect, useState } from "react";
import { NewByWords } from "@/ask/NewByWords";
import { folderOf } from "@/edit/names";
import { Finder } from "./Finder";
import { Shortcuts } from "./Shortcuts";

type Door = "find" | "keys" | "ask";
const Open = createContext<(door: Door, words?: string) => void>(() => {});

/** Opens the search, the shortcuts or a new workflow asked for in words, from any screen. */
export const useDoor = () => useContext(Open);

const TYPING = "input, textarea, select, [contenteditable=true]";

/** The keys that work on every screen, and what they open. */
export function Doors({ children }: { children: ReactNode }) {
	const [door, setDoor] = useState<Door | null>(null);
	useEffect(() => {
		const press = (event: KeyboardEvent) => {
			const find = (event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "k";
			if (find) {
				event.preventDefault();
				// Over an open dialog it would leave what the person was writing.
				if (!document.querySelector("dialog[open]:not(.finder)")) setDoor((now) => (now === "find" ? null : "find"));
				return;
			}
			const typing = event.target instanceof Element && event.target.closest(TYPING);
			if (event.key === "?" && !typing && !document.querySelector("dialog[open]")) setDoor("keys");
		};
		addEventListener("keydown", press);
		return () => removeEventListener("keydown", press);
	}, []);
	const path = useRouterState({ select: (state) => state.location.pathname });
	const [words, setWords] = useState<string>();
	const open = useCallback((next: Door, said?: string) => {
		setWords(said);
		setDoor(next);
	}, []);
	const close = () => setDoor(null);
	return (
		<Open value={open}>
			{children}
			{door === "find" && <Finder onClose={close} />}
			{door === "ask" && <NewByWords words={words} folder={path.startsWith("/w/") ? folderOf(decodeURIComponent(path.slice(3))) : ""} onClose={close} />}
			{door === "keys" && <Shortcuts onClose={close} />}
		</Open>
	);
}
