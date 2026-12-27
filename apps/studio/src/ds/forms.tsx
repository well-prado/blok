import { t } from "@/lib/lang";
import { type KeyboardEvent, type ReactNode, useEffect, useId, useRef, useState } from "react";
import { Icon, Mark, cx } from "./basics";
import type { IconName } from "./icons";
import { MenuItem, type Place, Popover, below } from "./overlays";

export function Input(p: { label?: string; value: string; onChange: (value: string) => void; placeholder?: string; type?: string; mono?: boolean; error?: string; autoFocus?: boolean; multiline?: boolean; rows?: number }) {
	const id = useId();
	const shared = {
		className: cx("in", p.mono !== false && "m"),
		placeholder: p.placeholder,
		value: p.value,
		autoFocus: p.autoFocus,
		"aria-invalid": p.error ? (true as const) : undefined,
		"aria-describedby": p.error ? id : undefined,
	};
	return (
		<label className="lab">
			{p.label}
			{p.multiline ? (
				<textarea {...shared} rows={p.rows ?? 6} spellCheck={false} onChange={(event) => p.onChange(event.target.value)} />
			) : (
				<input {...shared} type={p.type ?? "text"} spellCheck={false} onChange={(event) => p.onChange(event.target.value)} />
			)}
			{p.error && (
				<span id={id} role="alert" className="err">
					<Mark color="red" />
					{p.error}
				</span>
			)}
		</label>
	);
}

export interface Option {
	value: string;
	text: string;
}

export function Select(p: { label: string; value: string; options: Option[]; onChange: (value: string) => void }) {
	const [at, setAt] = useState<{ place: Place; width: number } | null>(null);
	const chosen = p.options.find((option) => option.value === p.value)?.text ?? p.value;
	return (
		<div className="lab">
			<span>{p.label}</span>
			<button
				type="button"
				className="in"
				aria-haspopup="menu"
				aria-expanded={!!at}
				aria-label={`${p.label}: ${chosen}`}
				onClick={(event) => {
					const width = event.currentTarget.offsetWidth;
					setAt({ place: below(event.currentTarget, width), width });
				}}
				style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}
			>
				<span className="cut">{chosen}</span>
				<span style={{ color: "var(--t3)", display: "flex" }}>
					<Icon name="down" />
				</span>
			</button>
			{at && (
				<Popover label={p.label} at={at.place} width={at.width} onClose={() => setAt(null)}>
					{p.options.map((option) => (
						<MenuItem
							key={option.value}
							selected={option.value === p.value}
							onClick={() => {
								p.onChange(option.value);
								setAt(null);
							}}
						>
							<span className="cut">{option.text}</span>
						</MenuItem>
					))}
				</Popover>
			)}
		</div>
	);
}

/** One of a few, chosen from a button of a bar. */
export function Choice(p: { label: string; value: string; options: Option[]; icon?: IconName; onChange: (value: string) => void; width?: number }) {
	const [at, setAt] = useState<Place | null>(null);
	const chosen = p.options.find((option) => option.value === p.value)?.text ?? p.value;
	return (
		<>
			<button type="button" className="b so drop" aria-haspopup="menu" aria-expanded={!!at} aria-label={`${p.label}: ${chosen}`} onClick={(event) => setAt(at ? null : below(event.currentTarget, p.width ?? 220, "right"))}>
				{p.icon && <Icon name={p.icon} />}
				<span className="cut">{chosen}</span>
				<Icon name="down" size={14} />
			</button>
			{at && (
				<Popover label={p.label} at={at} width={p.width ?? 220} onClose={() => setAt(null)}>
					{p.options.map((option) => (
						<MenuItem
							key={option.value}
							selected={option.value === p.value}
							onClick={() => {
								p.onChange(option.value);
								setAt(null);
							}}
						>
							<span className="cut" style={{ display: "block" }}>
								{option.text}
							</span>
						</MenuItem>
					))}
				</Popover>
			)}
		</>
	);
}

export function Search(p: { value: string; onChange: (value: string) => void; placeholder?: string; width?: number | string; onKeyDown?: (event: KeyboardEvent) => void; autoFocus?: boolean }) {
	const text = p.placeholder ?? t("Buscar");
	return (
		<label style={{ position: "relative", display: "block", width: p.width ?? 260 }}>
			<span style={{ position: "absolute", left: 12, top: 10, color: "var(--t3)", display: "flex" }}>
				<Icon name="search" />
			</span>
			<input
				className="in"
				aria-label={text}
				placeholder={text}
				value={p.value}
				autoFocus={p.autoFocus}
				spellCheck={false}
				onKeyDown={p.onKeyDown}
				onChange={(event) => p.onChange(event.target.value)}
				style={{ paddingLeft: 36 }}
			/>
		</label>
	);
}

export function Switch({ checked, onChange, label, disabled }: { checked: boolean; onChange: (on: boolean) => void; label: string; disabled?: boolean }) {
	return (
		<button type="button" role="switch" aria-checked={checked} aria-label={label} disabled={disabled} className={cx("sw", checked && "on")} onClick={() => onChange(!checked)}>
			<span />
		</button>
	);
}

/** The square of a table row a person picks. */
export function Tick({ checked, onChange, label }: { checked: boolean; onChange: (on: boolean) => void; label: string }) {
	return (
		<button
			type="button"
			role="checkbox"
			aria-checked={checked}
			aria-label={label}
			className={cx("tick-box", checked && "on")}
			onClick={(event) => {
				event.preventDefault();
				event.stopPropagation();
				onChange(!checked);
			}}
		>
			{checked && <Icon name="check" size={12} />}
		</button>
	);
}

export function Tabs<T extends string>(p: { label: string; items: { value: T; text: string }[]; value: T; onChange: (value: T) => void; compact?: boolean }) {
	const row = useRef<HTMLElement>(null);
	// On a phone the row may be wider than the page: the one in use is brought into view.
	// biome-ignore lint/correctness/useExhaustiveDependencies: it moves when the choice or the row does
	useEffect(() => {
		const on = row.current?.querySelector<HTMLElement>(".on");
		if (row.current && on) row.current.scrollLeft = on.offsetLeft - (row.current.clientWidth - on.offsetWidth) / 2;
	}, [p.value, p.items.length]);
	return (
		<nav ref={row} aria-label={p.label} className="pan tabs">
			{p.items.map((item) => (
				<button
					key={item.value}
					type="button"
					aria-current={item.value === p.value ? "page" : undefined}
					className={cx("b", item.value === p.value && "on")}
					onClick={() => p.onChange(item.value)}
					style={{ height: p.compact ? 28 : 32 }}
				>
					{item.text}
				</button>
			))}
		</nav>
	);
}

/** A name and a value of an open block. A blue mark says that the value comes from another block. */
export function Field({ label, children, fromData, onClick }: { label: string; children: ReactNode; fromData?: boolean; onClick?: () => void }) {
	const inside = (
		<>
			{fromData && <Mark color="data" size={8} />}
			<span className="cut">{children}</span>
		</>
	);
	return (
		<div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
			<span className="field-name">{label}</span>
			{onClick ? (
				<button type="button" className="m field" onClick={onClick}>
					{inside}
				</button>
			) : (
				<div className="m field">{inside}</div>
			)}
		</div>
	);
}
