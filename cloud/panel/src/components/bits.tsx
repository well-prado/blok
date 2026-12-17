import { AlertTriangle, Check, Copy, Loader2, Moon } from "lucide-react";
import { type ReactNode, useState } from "react";
import { Button } from "@/components/ui/button";
import type { Plan, ProjectStatus, Trigger } from "@/lib/api";
import { copy } from "@/lib/hooks";
import { cn } from "@/lib/utils";
import { BlokMark } from "./Shell";

/** GitHub's mark, from the design (lucide dropped brand icons). */
export function GithubIcon({ className }: { className?: string }) {
	return (
		<svg
			viewBox="0 0 24 24"
			fill="none"
			stroke="currentColor"
			strokeWidth="2"
			strokeLinecap="round"
			strokeLinejoin="round"
			aria-hidden="true"
			className={cn("size-4", className)}
		>
			<path d="M15 22v-4a4.8 4.8 0 0 0-1-3.5c3 0 6-2 6-5.5.08-1.25-.27-2.48-1-3.5.28-1.15.28-2.35 0-3.5 0 0-1 0-3 1.5-2.64-.5-5.36-.5-8 0C6 2 5 2 5 2c-.3 1.15-.3 2.35 0 3.5A5.4 5.4 0 0 0 4 9c0 3.5 3 5.5 6 5.5-.39.49-.68 1.05-.85 1.65-.17.6-.22 1.23-.15 1.85v4" />
			<path d="M9 18c-4.51 2-5-2-7-2" />
		</svg>
	);
}

const STATUS: Record<ProjectStatus, { label: string; fg: string; bg: string; dot?: string }> = {
	running: { label: "Running", fg: "text-[#15803d]", bg: "bg-[#f0fdf4]", dot: "bg-[#22c55e]" },
	asleep: { label: "Asleep", fg: "text-[#475569]", bg: "bg-[#f1f5f9]" },
	deploying: { label: "Deploying", fg: "text-[#1d4ed8]", bg: "bg-[#eff6ff]" },
	failed: { label: "Failed", fg: "text-[#b91c1c]", bg: "bg-[#fef2f2]", dot: "bg-[#ef4444]" },
};

export function StatusLabel({ status, pill }: { status: ProjectStatus; pill?: boolean }) {
	const s = STATUS[status];
	return (
		<span
			className={cn(
				"inline-flex items-center gap-1.5 text-[13px] font-medium",
				s.fg,
				pill && ["rounded-full px-2.5 py-[3px]", s.bg],
			)}
		>
			{s.dot && <span aria-hidden="true" className={cn("size-2 rounded-full", s.dot)} />}
			{status === "asleep" && <Moon aria-hidden="true" className="size-[13px]" strokeWidth={2.2} />}
			{status === "deploying" && <Loader2 aria-hidden="true" className="size-[13px] animate-spin" strokeWidth={2.6} />}
			{s.label}
		</span>
	);
}

const PLANS: { id: Plan; name: string; line: string; price: string; detail?: string }[] = [
	{
		id: "hibernate",
		name: "Hibernate",
		line: "Sleeps when idle, wakes in about 3 s",
		price: "$0 while asleep · pay per second awake",
	},
	{
		id: "always_on",
		name: "Always-on",
		line: "Never sleeps · your own domain",
		price: "about $6–20 a month",
		detail: "0.25 vCPU · 0.5 GiB · ",
	},
];

/** The two plan cards, as native radios (arrow keys move between them). */
export function PlanPicker({
	value,
	onChange,
	detailed,
	disabled,
}: {
	value: Plan;
	onChange: (p: Plan) => void;
	detailed?: boolean;
	disabled?: boolean;
}) {
	return (
		<div role="radiogroup" aria-label="Plan" className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,230px),1fr))] gap-3">
			{PLANS.map((p) => {
				const on = value === p.id;
				return (
					<label
						key={p.id}
						className={cn(
							"relative flex cursor-pointer flex-col gap-1 rounded-xl p-4 has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-offset-2 has-[:focus-visible]:outline-blok-600",
							on ? "bg-[#f6fef9] shadow-[0_0_0_2px_#2BCD71]" : "bg-white shadow-[0_0_0_1px_#e5e5e5]",
							disabled && "cursor-default",
							disabled && !on && "opacity-50",
						)}
					>
						<span className="flex items-center gap-2">
							<input
								type="radio"
								name="plan"
								value={p.id}
								checked={on}
								disabled={disabled}
								onChange={() => onChange(p.id)}
								className="absolute size-px opacity-0"
							/>
							<span className="text-[15px] font-semibold">{p.name}</span>
							<span
								aria-hidden="true"
								className={cn(
									"ml-auto box-border size-[18px] rounded-full bg-white",
									on ? "border-[6px] border-blok" : "border-2 border-[#d4d4d4]",
								)}
							/>
						</span>
						<span className="text-[#404040]">{p.line}</span>
						<span className="text-[13px] text-muted-foreground">
							{detailed && p.detail}
							{p.price}
						</span>
					</label>
				);
			})}
		</div>
	);
}

export function ErrorState({ error, retry, className }: { error: unknown; retry?: () => void; className?: string }) {
	const message = error instanceof Error ? error.message : "Something went wrong.";
	return (
		<div
			role="alert"
			className={cn(
				"flex flex-wrap items-center gap-3 rounded-[14px] border border-[#fecaca] bg-white p-4 text-[#b91c1c]",
				className,
			)}
		>
			<AlertTriangle aria-hidden="true" className="size-4 flex-none" />
			<span className="min-w-0 flex-1 text-foreground">{message}</span>
			{retry && (
				<Button variant="outline" size="sm" onClick={retry}>
					Try again
				</Button>
			)}
		</div>
	);
}

export function Empty({ children }: { children: ReactNode }) {
	return (
		<div className="rounded-[14px] border border-dashed border-[#d4d4d4] p-12 text-center text-muted-foreground">
			{children}
		</div>
	);
}

export function Soon() {
	return (
		<span className="rounded-md bg-[#f5f5f5] px-1.5 py-0.5 text-[12px] font-medium text-[#525252]">Soon</span>
	);
}

export function CopyButton({ text, label, dark }: { text: string; label: string; dark?: boolean }) {
	const [done, setDone] = useState(false);
	return (
		<Button
			type="button"
			variant="outline"
			size="sm"
			aria-label={done ? `Copied ${label}` : `Copy ${label}`}
			className={cn(dark && "border-[#3f3f46] bg-[#18181b] text-[#e5e5e5] hover:bg-[#27272a]")}
			onClick={async () => {
				setDone(await copy(text));
				setTimeout(() => setDone(false), 1500);
			}}
		>
			{done ? <Check aria-hidden="true" /> : <Copy aria-hidden="true" />}
			{done ? "Copied" : "Copy"}
		</Button>
	);
}

const TRIGGER_COLOR: Record<Trigger["type"], string> = {
	http: "#93c5fd",
	cron: "#fcd34d",
	mcp: "#7ee2a8",
	queue: "#c4b5fd",
};

/** The dark preview of an API app: a few of its triggers, or why it failed. */
export function ProjectTile({
	triggers,
	error,
	className,
}: {
	triggers?: Trigger[];
	error?: string | null;
	className?: string;
}) {
	return (
		<div
			aria-hidden="true"
			className={cn(
				"flex flex-col gap-[7px] overflow-hidden px-6 py-[22px] font-mono text-[13px]",
				error ? "bg-[#1a0d0d]" : "bg-log",
				className,
			)}
		>
			{(triggers ?? []).slice(0, 5).map((t) => {
				const [method, ...rest] = t.label.split(" ");
				const http = t.type === "http" && rest.length > 0;
				return (
					<div key={`${t.type}${t.label}`} className="flex gap-2.5 whitespace-nowrap">
						<span className="min-w-11" style={{ color: TRIGGER_COLOR[t.type] }}>
							{http ? method : t.type}
						</span>
						<span className="truncate text-[#d4d4d4]">{http ? rest.join(" ") : t.label}</span>
					</div>
				);
			})}
			{!triggers?.length && !error && <BlokMark className="m-auto h-10 w-[50px] opacity-90" />}
			{error && (
				<div className="flex gap-2.5 whitespace-nowrap">
					<span className="min-w-11 text-[#f87171]">ERR</span>
					<span className="truncate text-[#d4d4d4]">{error}</span>
				</div>
			)}
		</div>
	);
}
