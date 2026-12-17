import type { FailedStep, Plan } from "./api";

/** "Deploy #3 failed at the build". */
export const STEP_NAME: Record<FailedStep, string> = {
	source: "the source download",
	build: "the build",
	database: "the database step",
	release: "the release",
	ready: "the health check",
};

/** Seconds between two ISO times, or null when either is missing. */
export const span = (from: string | null, to: string | null) => (from && to ? (Date.parse(to) - Date.parse(from)) / 1000 : null);

export function ago(iso: string, now = Date.now()) {
	const s = Math.max(0, (now - Date.parse(iso)) / 1000);
	if (s < 45) return "now";
	if (s < 3600) return `${Math.round(s / 60)}m ago`;
	if (s < 86400) return `${Math.round(s / 3600)}h ago`;
	const d = Math.round(s / 86400);
	return d === 1 ? "1d ago" : `${d}d ago`;
}

export function mmss(seconds: number) {
	const s = Math.max(0, Math.floor(seconds));
	return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

/** 1:20 for a minute or more, else "31 s". */
export function took(seconds: number) {
	return seconds >= 60 ? mmss(seconds) : `${Math.round(seconds * 10) / 10} s`;
}

export function clock(iso: string, seconds = false) {
	return new Date(iso).toLocaleTimeString("en-GB", {
		hour: "2-digit",
		minute: "2-digit",
		second: seconds ? "2-digit" : undefined,
	});
}

export function usd(n: number) {
	return `$${n.toFixed(2)}`;
}

export const host = (url: string) => url.replace(/^https?:\/\//, "").replace(/\/$/, "");

export const PLAN_NAME: Record<Plan, string> = { hibernate: "Hibernate", always_on: "Always-on" };

export const REGION_NAME: Record<string, string> = {
	centralus: "Central US",
	eastus2: "East US 2",
	brazilsouth: "Brazil South",
};

export const regionName = (id: string) => REGION_NAME[id] ?? id;

export const rootLabel = (root: string) => (root ? root : "/ (repository root)");
