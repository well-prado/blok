import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import type { RunDetail } from "@/api/types";
import { Button, Icon, Input, MenuItem, Mono } from "@/ds";
import { ago } from "@/lib/format";
import { t } from "@/lib/lang";
import { tests } from "@/tests/api";
import type { Try } from "./api";

export type With = Pick<Try, "request" | "case" | "run">;

/** What the draft runs with: the last real request, a test's, or one written here. */
export function TryPanel({ workflow, last, typed, onRun, onClose }: { workflow: string; last: RunDetail | null; typed: { body: unknown } | null; onRun: (request: With) => void; onClose: () => void }) {
	const cases = useQuery({ ...tests.list(), retry: false }).data?.files.find((file) => file.id === workflow)?.cases ?? [];
	const body = (last?.run.input.kept ? (last.run.input.value as { body?: unknown } | null)?.body : undefined) ?? {};
	const [text, setText] = useState(() => JSON.stringify(typed ? typed.body : body, null, 2) ?? "");
	const [error, setError] = useState<string>();
	const [chosen, setChosen] = useState(last && !typed ? "last" : "own");
	const run = () => {
		if (chosen === "last" && last && text === JSON.stringify(body, null, 2)) return onRun({ run: last.run.id });
		if (chosen.startsWith("case:")) return onRun({ case: chosen.slice(5) });
		try {
			onRun({ request: { body: text.trim() ? JSON.parse(text) : undefined } });
		} catch {
			setError(t("Não é um JSON"));
		}
	};
	const pick = (what: string, next?: string) => {
		setChosen(what);
		setError(undefined);
		if (next !== undefined) setText(next);
	};
	return (
		<section className="pan try" aria-label={t("Rodar com")}>
			<div className="dlg-top" style={{ padding: "12px 12px 4px 16px" }}>
				<h2 style={{ fontSize: 15 }}>{t("Rodar com")}</h2>
				<Button compact icon="x" label={t("Fechar")} onClick={onClose} />
			</div>
			<div className="scr" style={{ padding: "0 8px", maxHeight: 220, overflowY: "auto" }}>
				{last && (
					<MenuItem icon="clock" selected={chosen === "last"} onClick={() => pick("last", JSON.stringify(body, null, 2))} right={<Mono color="t3" size={12}>{ago(last.run.startedAtMs)}</Mono>}>
						{t("Último pedido")}
					</MenuItem>
				)}
				{cases.map((one) => (
					<MenuItem key={one} icon="check" selected={chosen === `case:${one}`} onClick={() => pick(`case:${one}`)}>
						{t("Teste:")} {one}
					</MenuItem>
				))}
				<MenuItem icon="file" selected={chosen === "own"} onClick={() => pick("own", "{}")}>
					{t("Vazio")}
				</MenuItem>
			</div>
			{!chosen.startsWith("case:") && (
				<div style={{ padding: "8px 16px 0" }}>
					<Input
						label={t("Corpo do pedido")}
						multiline
						value={text}
						error={error}
						onChange={(next) => {
							setText(next);
							setError(undefined);
						}}
					/>
				</div>
			)}
			<div style={{ padding: "12px 16px 16px", display: "grid" }}>
				<Button variant="primary" onClick={run}>
					<Icon name="play" /> {t("Rodar")}
				</Button>
			</div>
		</section>
	);
}
