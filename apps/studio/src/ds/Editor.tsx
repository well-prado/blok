import { type KeyboardEvent, useRef } from "react";

/**
 * Text to be written in, with its line numbers. Tab writes a tab as in any editor; after Escape it moves on, so that
 * nobody without a mouse is held here.
 */
export function Editor(p: { label: string; value: string; onChange: (text: string) => void; onSave?: () => void; error?: number[]; minLines?: number }) {
	const free = useRef(false);
	const lines = p.value.split("\n");
	const indent = /^\t/m.test(p.value) || p.label.endsWith(".go") ? "\t" : p.label.endsWith(".py") ? "    " : "  ";
	const key = (event: KeyboardEvent<HTMLTextAreaElement>) => {
		const area = event.currentTarget;
		if ((event.metaKey || event.ctrlKey) && (event.key === "s" || event.key === "Enter")) {
			event.preventDefault();
			p.onSave?.();
			return;
		}
		if (event.key === "Escape") {
			free.current = true;
			return;
		}
		if (event.key === "Tab" && !event.shiftKey && !free.current) {
			event.preventDefault();
			// Written as the person's own typing, so that undo takes it back.
			document.execCommand("insertText", false, indent);
		} else if (event.key === "Enter") {
			const line = area.value.slice(0, area.selectionStart).split("\n").at(-1) ?? "";
			const lead = /^\s*/.exec(line)?.[0] ?? "";
			if (lead || /[{[(:]\s*$/.test(line)) {
				event.preventDefault();
				document.execCommand("insertText", false, `\n${lead}${/[{[(:]\s*$/.test(line) ? indent : ""}`);
			}
		}
		if (event.key !== "Tab" && event.key !== "Shift") free.current = false;
	};
	const rows = Math.max(lines.length, p.minLines ?? 10);
	return (
		<div className="m scr editor" data-scroll>
			<div className="editor-no" aria-hidden="true">
				{Array.from({ length: rows }, (_, index) => (
					<span key={index} className={p.error?.includes(index + 1) ? "bad" : undefined}>
						{index < lines.length ? index + 1 : ""}
					</span>
				))}
			</div>
			<textarea
				aria-label={p.label}
				spellCheck={false}
				autoCapitalize="off"
				autoCorrect="off"
				wrap="off"
				rows={rows}
				cols={Math.max(40, ...lines.map((line) => line.replaceAll("\t", "        ").length + 2))}
				value={p.value}
				onChange={(event) => p.onChange(event.target.value)}
				onKeyDown={key}
			/>
		</div>
	);
}
