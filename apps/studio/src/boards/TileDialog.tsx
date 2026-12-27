import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { queries } from "@/api/hooks";
import { Button, Dialog, Input, type Option, Select } from "@/ds";
import type { BlokDashboard, DashboardPanel, PanelType } from "@/lib/dashboard/types";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { Board } from "./Board";
import { type Ask, BY, type By, MEASURES, type Measure, query, readQuery } from "./measures";

const WIDTHS: Option[] = [
	{ value: "6", text: t("Um quarto") },
	{ value: "8", text: t("Um terço") },
	{ value: "12", text: t("Metade") },
	{ value: "24", text: t("Inteira") },
];
const STATES: Option[] = [
	{ value: "", text: t("Todas") },
	{ value: "failed", text: t("Falharam") },
	{ value: "stuck", text: t("Presas") },
	{ value: "running", text: t("Rodando") },
	{ value: "waiting", text: t("Esperando") },
];
const LEVELS: Option[] = [
	{ value: "", text: t("Todas") },
	{ value: "error", text: t("Erros") },
	{ value: "warn", text: t("Avisos") },
];
const OWN = "own";
const COUNTS: PanelType[] = ["timeseries", "bar", "stat", "gauge", "table"];

/** A tile of a type, as it is before anybody says what it shows. */
export function freshTile(type: PanelType, id: number): DashboardPanel {
	const grid = { x: 0, y: 0, w: type === "stat" ? 6 : 12, h: type === "stat" ? 5 : 8 };
	if (type === "runs") return { id, title: t("Execuções"), type, options: { limit: 10 }, grid };
	if (type === "logs") return { id, title: "Logs", type, queries: [{ expr: "" }], grid };
	return asked({ id, title: MEASURES.runs.text, type, grid }, { measure: "runs", workflow: "", by: type === "bar" ? "workflow" : "" });
}

/** The tile with what it shows changed: a name nobody chose follows. */
function asked(tile: DashboardPanel, ask: Ask, before?: Measure): DashboardPanel {
	const { text, unit, decimals } = MEASURES[ask.measure];
	const { thresholds, min, max, decimals: _, ...rest } = tile;
	const kept = before === undefined || before === ask.measure ? { thresholds, min, max } : {};
	return { ...rest, ...kept, title: !tile.title || Object.values(MEASURES).some((one) => one.text === tile.title) ? text : tile.title, unit, decimals, queries: [query(ask, tile.type)] };
}

export function useWorkflowOptions(): Option[] {
	const found = useQuery(queries.workflows()).data ?? [];
	return found.map(({ id }) => ({ value: id, text: [...split(id).folders, split(id).name].join(" / ") }));
}

export function TileDialog({ board, minutes, tile: first, onDone, onClose }: { board: BlokDashboard; minutes: number; tile: DashboardPanel; onDone: (tile: DashboardPanel) => void; onClose: () => void }) {
	const [tile, setTile] = useState(first);
	const expr = tile.queries?.[0]?.expr ?? "";
	const read = readQuery(expr, tile.type);
	const [own, setOwn] = useState(!read);
	const counts = COUNTS.includes(tile.type) && tile.options?.source !== "logs" && (tile.queries?.length ?? 0) <= 1;
	const ask = own ? undefined : read;
	const set = (more: Partial<DashboardPanel>) => setTile((now) => ({ ...now, ...more }));
	const option = (more: DashboardPanel["options"]) => set({ options: { ...tile.options, ...more } });
	const change = (more: Partial<Ask>) => {
		if (!ask) return;
		const next = { ...ask, ...more };
		setTile((now) => asked(now, { ...next, by: MEASURES[next.measure].by.includes(next.by) ? next.by : "" }, ask.measure));
	};
	const workflows = [
		{ value: "", text: t("Todos") },
		...(board.variables?.some(({ name }) => name === "workflow") ? [{ value: "$workflow", text: t("O escolhido no painel") }] : []),
		...useWorkflowOptions(),
	];
	const seen = WIDTHS.some(({ value }) => value === String(tile.grid.w)) ? WIDTHS : [{ value: String(tile.grid.w), text: t("Como está") }, ...WIDTHS];
	return (
		<Dialog
			title={tile.title || t("Bloco do painel")}
			width={680}
			onClose={onClose}
			onSubmit={() => tile.title.trim() && onDone(tile)}
			actions={
				<>
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button variant="primary" submit disabled={!tile.title.trim()}>
						{t("Pronto")}
					</Button>
				</>
			}
		>
			<div className="fields">
				<div className="pair">
					<Input label={t("Título")} mono={false} value={tile.title} onChange={(title) => set({ title })} />
					<Select label={t("Largura")} value={String(tile.grid.w)} options={seen} onChange={(w) => set({ grid: { ...tile.grid, w: Number(w) } })} />
				</div>
				{counts && (
					<div className="pair">
						<Select
							label={t("Mostra")}
							value={ask?.measure ?? OWN}
							options={[...Object.entries(MEASURES).map(([value, { text }]) => ({ value, text })), { value: OWN, text: t("Outra conta") }]}
							onChange={(value) => {
								setOwn(value === OWN);
								if (value !== OWN) setTile((now) => asked(now, { measure: value as Measure, workflow: ask?.workflow ?? "", by: ask && MEASURES[value as Measure].by.includes(ask.by) ? ask.by : tile.type === "bar" ? "workflow" : "" }, ask?.measure));
							}}
						/>
						{ask && <Select label={t("De")} value={ask.workflow} options={workflows} onChange={(workflow) => change({ workflow })} />}
					</div>
				)}
				{counts && ask && tile.type !== "stat" && tile.type !== "gauge" && (
					<Select label={t("Separar por")} value={ask.by} options={MEASURES[ask.measure].by.map((value) => ({ value, text: BY[value] }))} onChange={(by) => change({ by: by as By })} />
				)}
				{counts && !ask && <Input label="PromQL" multiline rows={3} value={expr} onChange={(expr) => set({ queries: [{ ...tile.queries?.[0], expr }] })} />}
				{tile.type === "runs" && (
					<div className="pair">
						<Select label={t("De")} value={tile.options?.workflow ?? ""} options={workflows.filter(({ value }) => !value.startsWith("$"))} onChange={(workflow) => option({ workflow: workflow || undefined })} />
						<Select label={t("Estado")} value={tile.options?.status ?? ""} options={STATES} onChange={(status) => option({ status: status || undefined })} />
					</div>
				)}
				{tile.type === "logs" && (
					<div className="pair">
						<Input label={t("Com")} value={expr} onChange={(expr) => set({ queries: [{ expr }] })} />
						<Select label={t("Linhas|log")} value={tile.options?.level ?? ""} options={LEVELS} onChange={(level) => option({ level: level || undefined })} />
					</div>
				)}
				{tile.type === "text" && <Input label={t("Texto")} mono={false} multiline rows={4} value={tile.content ?? ""} onChange={(content) => set({ content })} />}
				<Board bare board={{ ...board, panels: [{ ...tile, grid: { x: 0, y: 0, w: 24, h: 7 } }] }} minutes={minutes} pick={{}} />
			</div>
		</Dialog>
	);
}
