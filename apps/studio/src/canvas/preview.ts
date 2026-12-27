import type { Block } from "./graph";
import type { Record as Ran } from "./play";
import { REDACTED, brief, count } from "@/lib/format";
import { t } from "@/lib/lang";

/** What a block shows of its result, by the shape of the value: the same drawing for the same thing. */
export type Preview =
	| { kind: "person"; name: string; sub: string }
	| { kind: "number"; value: string; unit: string }
	| { kind: "rows"; rows: [name: string, value: string][] }
	| { kind: "text"; text: string }
	| { kind: "http"; status: string; sub: string }
	| { kind: "each"; done: number; failed: number; total: number }
	| { kind: "image"; src: string }
	| { kind: "wait" }
	| { kind: "flow"; blocks: number }
	| { kind: "error"; text: string };

const HEIGHT: Record<Preview["kind"], number> = { person: 52, number: 40, rows: 0, text: 92, http: 60, each: 0, image: 164, wait: 104, flow: 34, error: 64 };

export function previewHeight(preview: Preview | null): number {
	if (!preview) return 0;
	if (preview.kind === "rows") return preview.rows.length * 27;
	if (preview.kind === "each") return Math.ceil(Math.min(preview.total, MOST_CELLS) / 10) * 17 + 25;
	return HEIGHT[preview.kind];
}

export const MOST_CELLS = 60;

type Item = { [key: string]: unknown };
const isItem = (value: unknown): value is Item => typeof value === "object" && value !== null && !Array.isArray(value);
const text = (value: unknown) => (typeof value === "string" && value.trim() ? value : undefined);
const NAMES = ["name", "nome", "title", "titulo", "label", "sku", "slug", "email"];
const nameOf = (item: Item) => NAMES.map((key) => text(item[key])).find(Boolean);
const IMAGE = /^data:image\/(?:png|jpeg|gif|webp|svg\+xml)[;,]/;

/** `pedidos: 12` as `12 pedidos`; anything else as its value. */
function aside(item: Item, name: string): string {
	for (const [key, value] of Object.entries(item)) {
		if (value === name || key === "id" || key.endsWith("_id")) continue;
		if (typeof value === "number") return `${count(value)} ${key}`;
		if (text(value)) return String(value);
	}
	return "";
}

function rowsOf(list: unknown[]): [string, string][] {
	return list.slice(0, 3).map((one, index): [string, string] => {
		if (!isItem(one)) return [String(index + 1), brief(one)];
		const entries = Object.entries(one).filter(([, value]) => typeof value !== "object");
		const name = nameOf(one) ?? (one.id == null ? undefined : t("nº {id}", { id: String(one.id) })) ?? brief(entries[0]?.[1]);
		const other = entries.find(([key, value]) => key !== "id" && value !== nameOf(one) && value !== entries[0]?.[1]);
		return [name, other ? brief(other[1]) : ""];
	});
}

export function ofValue(value: unknown): Preview | null {
	if (value == null) return null;
	if (typeof value === "number") return { kind: "number", value: count(value), unit: "" };
	if (value === REDACTED) return { kind: "rows", rows: [[t("valor"), t("escondido")]] };
	if (typeof value === "string") return IMAGE.test(value) ? { kind: "image", src: value } : value ? { kind: "text", text: value } : null;
	if (Array.isArray(value)) return value.length ? { kind: "rows", rows: rowsOf(value) } : null;
	if (!isItem(value)) return null;

	if (Array.isArray(value.rows)) {
		const [first] = value.rows;
		if (value.rows.length === 1 && isItem(first)) {
			const name = text(first.name) ?? text(first.nome);
			if (name) return { kind: "person", name, sub: aside(first, name) };
			return ofValue(first);
		}
		return value.rows.length ? { kind: "rows", rows: rowsOf(value.rows) } : { kind: "rows", rows: [[t("linhas"), "0"]] };
	}
	if (typeof value.status === "number" && value.status >= 100 && value.status < 600) {
		return { kind: "http", status: String(value.status), sub: text(value.contentType) ?? brief(value.body ?? "") };
	}
	const entries = Object.entries(value);
	const image = entries.find(([, one]) => typeof one === "string" && IMAGE.test(one));
	if (image) return { kind: "image", src: image[1] as string };
	if (entries.length === 1) {
		const [key = "", one] = entries[0] ?? [];
		if (typeof one === "number") return { kind: "number", value: count(one), unit: key };
		if (text(one) && String(one).length > 24) return { kind: "text", text: String(one) };
		if (isItem(one) || Array.isArray(one)) return ofValue(one);
	}
	const long = entries.find(([, one]) => typeof one === "string" && one.length > 24 && /\s/.test(one));
	if (long) return { kind: "text", text: String(long[1]) };
	return entries.length ? { kind: "rows", rows: entries.slice(0, 3).map(([key, one]) => [key, brief(one)]) } : null;
}

export function previewOf(block: Block, ran: Ran | undefined, blocksInside = 3): Preview | null {
	if (block.kind === "wait") return { kind: "wait" };
	if (block.kind !== "step") return null;
	if (block.calls) return { kind: "flow", blocks: Math.max(1, Math.min(4, blocksInside)) };
	if (!ran) return null;
	const { steps } = ran;
	if (block.each) {
		const failed = steps.filter((step) => step.state === "failed").length;
		return { kind: "each", done: steps.filter((step) => step.state === "succeeded").length, failed, total: steps.length };
	}
	const step = steps[0];
	if (step?.state === "failed") return { kind: "error", text: step.message ?? step.error ?? t("falhou") };
	return step?.output.kept ? ofValue(step.output.value) : null;
}

/** One line for a step inside a transaction. */
export function lineOf(ran: Pick<Ran, "steps"> | undefined): string {
	const step = ran?.steps[0];
	if (step?.state === "failed") return step.error ?? t("falhou");
	if (!step?.output.kept) return "";
	const shown = ofValue(step.output.value);
	switch (shown?.kind) {
		case "person":
			return shown.name;
		case "number":
			return shown.unit ? `${shown.unit} ${shown.value}` : shown.value;
		case "rows": {
			const [name = "", value = ""] = shown.rows[0] ?? [];
			return name === "id" ? t("nº {value}", { value }) : `${name} ${value}`;
		}
		case "text":
			return shown.text;
		default:
			return "";
	}
}
