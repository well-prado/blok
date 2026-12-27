import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import type { Definition, RunDetail } from "@/api/types";
import { Button, Icon, Input, MenuItem, Mono } from "@/ds";
import { REDACTED, ago } from "@/lib/format";
import { t } from "@/lib/lang";
import { tests } from "@/tests/api";
import type { Try } from "./api";
import { type Part, partsOf, requestFor } from "./request";

export type With = Pick<Try, "request" | "case" | "run">;

export type Typed = NonNullable<Try["request"]>;

const LABELS: Record<Part, string> = { body: t("Corpo do pedido"), query: t("Campos do endereço"), params: t("Partes do caminho") };
const written = (value: unknown) => JSON.stringify(value ?? {}, null, 2);

/** What the draft runs with: the last real request, a test's, or one written here. */
export function TryPanel(p: { workflow: string; definition: Definition; last: RunDetail | null; typed: Typed | null; onRun: (request: With) => void; onClose: () => void }) {
	const cases = useQuery({ ...tests.list(), retry: false }).data?.files.find((file) => file.id === p.workflow)?.cases ?? [];
	const [parts] = useState(() => partsOf(p.definition));
	const brought = (p.last?.run.input.kept ? p.last.run.input.value : null) as Partial<Record<Part, unknown>> | null;
	// The body goes when the run ends: what is left of it is no request to send again.
	const last = p.last && !parts.some((part) => brought?.[part] === REDACTED) ? p.last : null;
	const textsOf = (request: Partial<Record<Part, unknown>> | null) => Object.fromEntries(parts.map((part) => [part, written(request?.[part])]));
	const [fields] = useState(() => textsOf(Object.fromEntries(parts.map((part) => [part, requestFor(p.definition, part)]))));
	const [texts, setTexts] = useState<Record<string, string>>(() => (p.typed ? textsOf(p.typed) : last ? textsOf(brought) : fields));
	const [wrong, setWrong] = useState<Part>();
	const [chosen, setChosen] = useState(last && !p.typed ? "last" : "own");
	const run = () => {
		if (chosen === "last" && last && parts.every((part) => texts[part] === written(brought?.[part]))) return p.onRun({ run: last.run.id });
		if (chosen.startsWith("case:")) return p.onRun({ case: chosen.slice(5) });
		const request: Typed = {};
		for (const part of parts) {
			const text = texts[part]?.trim();
			try {
				if (text) request[part] = JSON.parse(text);
			} catch {
				return setWrong(part);
			}
		}
		p.onRun({ request });
	};
	const pick = (what: string, next?: Record<string, string>) => {
		setChosen(what);
		setWrong(undefined);
		if (next) setTexts(next);
	};
	return (
		<section className="pan try" aria-label={t("Rodar com")}>
			<div className="dlg-top" style={{ padding: "12px 12px 4px 16px" }}>
				<h2 style={{ fontSize: 15 }}>{t("Rodar com")}</h2>
				<Button compact icon="x" label={t("Fechar")} onClick={p.onClose} />
			</div>
			<div className="scr" style={{ padding: "0 8px", maxHeight: 220, overflowY: "auto" }}>
				{last && (
					<MenuItem icon="clock" selected={chosen === "last"} onClick={() => pick("last", textsOf(brought))} right={<Mono color="t3" size={12}>{ago(last.run.startedAtMs)}</Mono>}>
						{t("Último pedido")}
					</MenuItem>
				)}
				{cases.map((one) => (
					<MenuItem key={one} icon="check" selected={chosen === `case:${one}`} onClick={() => pick(`case:${one}`)}>
						{t("Teste:")} {one}
					</MenuItem>
				))}
				<MenuItem icon="file" selected={chosen === "own"} onClick={() => pick("own", fields)}>
					{Object.values(fields).some((text) => text !== "{}") ? t("Campos do pedido") : t("Vazio")}
				</MenuItem>
			</div>
			{!chosen.startsWith("case:") && (
				<div style={{ padding: "8px 16px 0", display: "grid", gap: 8 }}>
					{parts.map((part) => (
						<Input
							key={part}
							label={LABELS[part]}
							multiline
							value={texts[part] ?? ""}
							error={wrong === part ? t("Não é um JSON") : undefined}
							onChange={(next) => {
								setTexts({ ...texts, [part]: next });
								setWrong(undefined);
							}}
						/>
					))}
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
