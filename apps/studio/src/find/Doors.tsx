import { type ReactNode, createContext, useContext, useEffect, useMemo, useState } from "react";
import { Finder } from "./Finder";
import { Shortcuts } from "./Shortcuts";

type Door = "find" | "keys";
const Open = createContext<(door: Door) => void>(() => {});

/** Opens the search or the shortcuts, from any screen. */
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
	const close = () => setDoor(null);
	return (
		<Open value={useMemo(() => setDoor, [])}>
			{children}
			{door === "find" && <Finder onClose={close} />}
			{door === "keys" && <Shortcuts onClose={close} />}
		</Open>
	);
}
