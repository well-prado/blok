import { t } from "@/lib/lang";
import type { CSSProperties, MouseEvent, ReactNode } from "react";
import { ICONS, type IconName } from "./icons";

/** A colour of tokens.css, by its variable's name. */
export type Tone =
	| "green"
	| "gtxt"
	| "amber"
	| "atxt"
	| "red"
	| "rtxt"
	| "data"
	| "port"
	| "mb"
	| "runbar"
	| "wire"
	| "t1"
	| "t2"
	| "t3";

export const tone = (name: string) => `var(--${name})`;

export function cx(...names: (string | false | null | undefined)[]) {
	return names.filter(Boolean).join(" ");
}

export function Icon({ name, size = 16 }: { name: IconName; size?: number }) {
	return (
		<svg className="i" aria-hidden="true" width={size} height={size} viewBox="0 0 24 24">
			<path d={ICONS[name]} />
		</svg>
	);
}

export function Logo({ width = 40 }: { width?: number }) {
	return (
		<svg role="img" aria-label="BLOK" width={width} height={width * 0.8} viewBox="0 0 40 32" fill="var(--start)">
			<path d="M4.583 11.105a.72.72 0 0 1 1.016 0l4.372 4.385a.72.72 0 0 1 0 1.02l-4.372 4.385a.72.72 0 0 1-1.016 0L.21 16.51a.72.72 0 0 1 0-1.02zM34.401 11.105a.72.72 0 0 1 1.016 0l4.373 4.385a.72.72 0 0 1 0 1.02l-4.373 4.385a.72.72 0 0 1-1.016 0l-4.372-4.385a.72.72 0 0 1 0-1.02z" />
			<path
				fillRule="evenodd"
				d="M20.71 11.197a1.45 1.45 0 0 0-1.42 0l-3.293 1.85a1.46 1.46 0 0 0-.744 1.273v3.36c0 .528.284 1.015.744 1.273l3.292 1.85c.442.248.98.248 1.422 0l3.292-1.85a1.46 1.46 0 0 0 .744-1.273v-3.36c0-.528-.285-1.015-.744-1.273zm8.381.552c0-.528-.284-1.015-.744-1.273l-7.636-4.29a1.45 1.45 0 0 0-1.422 0l-7.636 4.29a1.46 1.46 0 0 0-.744 1.273v8.502c0 .528.285 1.015.744 1.273l7.636 4.29c.442.248.98.248 1.422 0l7.636-4.29a1.46 1.46 0 0 0 .744-1.273z"
			/>
		</svg>
	);
}

/** The small diamond that says a state by its colour. */
export function Mark({ color = "port", size = 9, live }: { color?: Tone; size?: number; live?: boolean }) {
	return (
		<span
			aria-hidden="true"
			className={cx("mark", live && "lv")}
			style={{ width: size, height: size, background: tone(color) }}
		/>
	);
}

/** Data in the fixed width face: ids, times and counts. */
export function Mono({ children, color = "t2", size = 13 }: { children?: ReactNode; color?: Tone; size?: number }) {
	return (
		<span className="m" style={{ fontSize: size, color: tone(color) }}>
			{children}
		</span>
	);
}

export function Tile({ icon, size = 32 }: { icon: IconName; size?: number }) {
	return (
		<span className="tile" style={{ width: size, height: size }}>
			<Icon name={icon} size={17} />
		</span>
	);
}

export interface ButtonProps {
	variant?: "primary" | "secondary" | "danger" | "quiet";
	icon?: IconName;
	children?: ReactNode;
	/** What it does, for a button with only an icon. */
	label?: string;
	compact?: boolean;
	selected?: boolean;
	disabled?: boolean;
	submit?: boolean;
	onClick?: (event: MouseEvent) => void;
	style?: CSSProperties;
}

const VARIANT = { primary: "go", secondary: "so", danger: "no", quiet: "" };

export function Button({ variant = "quiet", icon, children, label, compact, selected, disabled, submit, onClick, style }: ButtonProps) {
	const only = children == null;
	const height = compact ? 32 : 36;
	return (
		<button
			type={submit ? "submit" : "button"}
			className={cx("b", VARIANT[variant], selected && "on")}
			aria-label={label}
			title={only ? label : undefined}
			disabled={disabled}
			onClick={onClick}
			style={{ height, ...(only ? { width: height, padding: 0 } : null), ...style }}
		>
			{icon && <Icon name={icon} size={only && !compact ? 18 : 16} />}
			{children}
		</button>
	);
}

export function Chip({ children, onRemove }: { children: string; onRemove: () => void }) {
	return (
		<button type="button" className="b so" aria-label={t("Tirar {children}", { children })} onClick={onRemove} style={{ height: 32, padding: "0 10px" }}>
			{children}
			<Icon name="x" size={13} />
		</button>
	);
}

export function Keys({ keys }: { keys: string[] }) {
	return (
		<span style={{ display: "inline-flex", gap: 4 }}>
			{keys.map((key) => (
				<kbd key={key} className="kb m">
					{key}
				</kbd>
			))}
		</span>
	);
}

/** What a page shows for a moment while it reads: nothing for 200 ms, then a quiet shape. */
export function Skeleton({ width = 120, height = 10, radius = 5 }: { width?: number | string; height?: number; radius?: number }) {
	return <span className="sk" aria-hidden="true" style={{ width, height, borderRadius: radius, maxWidth: "100%" }} />;
}
