import { t } from "@/lib/lang";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Button, Mark, type Tone, cx } from "./basics";
import type { IconName } from "./icons";
import { Icon } from "./basics";

export function MenuItem(p: { icon?: IconName; children: ReactNode; right?: ReactNode; danger?: boolean; selected?: boolean; disabled?: boolean; onClick?: () => void }) {
	return (
		<button type="button" role="menuitem" className={cx("it", p.selected && "on")} disabled={p.disabled} onClick={p.onClick}>
			{p.icon && (
				<span style={{ display: "flex", color: p.danger ? "var(--rtxt)" : "var(--t2)" }}>
					<Icon name={p.icon} />
				</span>
			)}
			<span style={{ flex: 1, minWidth: 0, color: p.danger ? "var(--rtxt)" : undefined }}>{p.children}</span>
			{p.right}
		</button>
	);
}

export function Divider() {
	return <div style={{ height: 1, background: "var(--line)", margin: "6px 0" }} />;
}

export interface Place {
	left?: number;
	right?: number;
	top?: number;
	bottom?: number;
}

/** A floating panel at a place of the window. Escape and a press outside close it. */
export function Popover(p: { label: string; at: Place; width?: number; role?: "menu" | "dialog"; onClose: () => void; children: ReactNode }) {
	const box = useRef<HTMLDivElement>(null);
	// An open dialog makes the rest of the page deaf: what opens from it stands in it.
	const [home] = useState(() => document.querySelector("dialog[open]") ?? document.body);
	const close = useRef(p.onClose);
	close.current = p.onClose;
	useEffect(() => {
		const before = document.activeElement;
		box.current?.querySelector<HTMLElement>("button, input")?.focus({ preventScroll: true });
		const press = (event: PointerEvent) => {
			const target = event.target as Element;
			if (box.current?.contains(target)) return;
			// The list of a field of this one stands after it in the page, not inside.
			const other = target.closest?.(".over");
			if (other && box.current && box.current.compareDocumentPosition(other) & Node.DOCUMENT_POSITION_FOLLOWING) return;
			close.current();
		};
		const key = (event: KeyboardEvent) => {
			// The keys are of the one opened last.
			if ([...document.querySelectorAll(".over")].at(-1) !== box.current) return;
			if (event.key === "Escape") {
				event.stopPropagation();
				// The dialog below it stays open.
				event.preventDefault();
				close.current();
			}
			if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
			const items = [...(box.current?.querySelectorAll<HTMLElement>(".it:not(:disabled)") ?? [])];
			if (!items.length) return;
			event.preventDefault();
			const step = event.key === "ArrowDown" ? 1 : -1;
			const now = items.indexOf(document.activeElement as HTMLElement);
			items[(now + step + items.length) % items.length]?.focus();
		};
		// The press that opened it is still under way.
		const wait = setTimeout(() => addEventListener("pointerdown", press, true));
		addEventListener("keydown", key, true);
		return () => {
			clearTimeout(wait);
			removeEventListener("pointerdown", press, true);
			removeEventListener("keydown", key, true);
			if (before instanceof HTMLElement && before.isConnected) before.focus({ preventScroll: true });
		};
	}, []);
	return createPortal(
		<div ref={box} className="pan app over scr" role={p.role ?? "menu"} aria-label={p.label} style={{ ...p.at, width: p.width ?? 240 }}>
			{p.children}
		</div>,
		home,
	);
}

/** Below an element, or above it where there is more room, inside the window. */
export function below(element: Element, width = 240, align: "left" | "right" = "left"): Place {
	const box = element.getBoundingClientRect();
	const left = align === "left" ? box.left : box.right - width;
	const side = { left: Math.max(8, Math.min(left, innerWidth - width - 8)) };
	const under = innerHeight - box.bottom;
	return under < 240 && box.top > under ? { ...side, bottom: innerHeight - box.top + 6 } : { ...side, top: box.bottom + 6 };
}

export function Dialog(p: { title: string; width?: number; onClose: () => void; children?: ReactNode; actions?: ReactNode; onSubmit?: () => void }) {
	const box = useRef<HTMLDialogElement>(null);
	useEffect(() => {
		const dialog = box.current;
		if (!dialog || dialog.open) return;
		dialog.showModal();
		// The browser would start at the button that closes it.
		dialog.querySelector<HTMLElement>(".in")?.focus();
	}, []);
	return (
		<dialog
			ref={box}
			className="dlg app"
			aria-label={p.title}
			style={{ maxWidth: p.width ?? 480 }}
			onCancel={(event) => {
				event.preventDefault();
				p.onClose();
			}}
			onPointerDown={(event) => {
				if (event.target === box.current) p.onClose();
			}}
		>
			<form
				className="pan"
				onSubmit={(event) => {
					event.preventDefault();
					p.onSubmit?.();
				}}
			>
				<div className="dlg-top">
					<h2>{p.title}</h2>
					<Button compact icon="x" label={t("Fechar")} onClick={p.onClose} />
				</div>
				<div style={{ padding: "14px 20px 20px" }}>{p.children}</div>
				{p.actions && <div className="dlg-end">{p.actions}</div>}
			</form>
		</dialog>
	);
}

export function Toast({ color = "green", children, action }: { color?: Tone; children: ReactNode; action?: ReactNode }) {
	return (
		<div role="status" className="pan toast" style={{ padding: `0 ${action ? 8 : 18}px 0 18px` }}>
			<Mark color={color} />
			{children}
			{action}
		</div>
	);
}
