import { useState } from "react";
import { Button, Input, type Place, Popover, Select } from "@/ds";
import { t } from "@/lib/lang";
import type { Filter, Op, TableColumn } from "./api";
import { OPS, opsFor, valued } from "./words";

const TRUTH = [
	{ value: "true", text: t("sim") },
	{ value: "false", text: t("não") },
];

/** One more thing the rows must be. */
export function FilterBox({ at, columns, column: first, onClose, onAdd }: { at: Place; columns: TableColumn[]; column?: string; onClose: () => void; onAdd: (filter: Filter) => void }) {
	const open = columns.filter((column) => !column.hidden && opsFor(column).length > 0);
	const start = open.find((column) => column.name === first) ?? open.find((column) => !column.key) ?? open[0];
	const [name, setName] = useState(start?.name ?? "");
	const column = open.find((one) => one.name === name);
	const ops = column ? opsFor(column) : [];
	const [picked, setOp] = useState<Op>("is");
	const op = ops.includes(picked) ? picked : (ops[0] ?? "is");
	const [typed, setTyped] = useState("");
	const value = column?.kind === "bool" ? (typed === "false" ? "false" : "true") : typed;
	const asks = valued(op);
	const wrong = asks && column?.kind === "number" && value.trim() !== "" && !Number.isFinite(Number(value.replace(",", ".")));
	const ready = !!column && !wrong && (!asks || value !== "");
	const add = () => ready && onAdd({ column: name, op, value: asks ? (column?.kind === "number" ? value.trim().replace(",", ".") : value) : "" });
	return (
		<Popover label={t("Filtrar")} role="dialog" at={at} width={340} onClose={onClose}>
			<form
				className="filters"
				onSubmit={(event) => {
					event.preventDefault();
					add();
				}}
			>
				<Select label={t("Coluna")} value={name} options={open.map((one) => ({ value: one.name, text: one.name }))} onChange={setName} />
				<Select label={t("Condição")} value={op} options={ops.map((one) => ({ value: one, text: OPS[one] }))} onChange={(next) => setOp(next as Op)} />
				{asks && (column?.kind === "bool" ? <Select label={t("Valor")} value={value} options={TRUTH} onChange={setTyped} /> : <Input label={t("Valor")} value={typed} onChange={setTyped} error={wrong ? t("Escreva um número") : undefined} />)}
				<div style={{ display: "flex", justifyContent: "flex-end", gap: 8 }}>
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button submit variant="primary" disabled={!ready}>
						{t("Filtrar")}
					</Button>
				</div>
			</form>
		</Popover>
	);
}
