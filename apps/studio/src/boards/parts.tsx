import { useNavigate } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { isAway, useAbsent } from "@/api/absent";
import { useAbout } from "@/api/hooks";
import { isOff } from "@/api/observe";
import { Button, Choice, Empty, Tabs } from "@/ds";
import { day } from "@/lib/format";
import { t } from "@/lib/lang";
import { Trouble } from "@/shell/Page";
import { Command } from "@/shell/copy";
import { RANGES } from "./search";

const PLACES = [
	{ value: "/panels", text: t("Painéis") },
	{ value: "/panels/logs", text: "Logs" },
	{ value: "/panels/alerts", text: t("Alertas") },
] as const;

export function BoardBar({ at, children }: { at: (typeof PLACES)[number]["value"]; children?: ReactNode }) {
	const go = useNavigate();
	const absent = useAbsent();
	return (
		<div className="bar">
			<Tabs label={t("Ver")} items={[...PLACES]} value={at} onChange={(to) => go({ to })} />
			<span style={{ flex: 1 }} />
			{absent.length > 0 && at !== "/panels/alerts" && (
				<span role="status" title={absent.map((one) => one.replica).join("\n")} style={{ color: "var(--amber)" }}>
					{absent.length === 1 ? t("Falta 1 réplica") : t("Faltam {count} réplicas", { count: absent.length })}
				</span>
			)}
			{children}
		</div>
	);
}

export function Range({ value, onChange }: { value: number; onChange: (minutes: number) => void }) {
	return <Choice label={t("Período")} icon="clock" width={150} value={String(value)} options={RANGES} onChange={(minutes) => onChange(Number(minutes))} />;
}

/** The period is longer than what there are numbers of. */
export const Since = ({ at }: { at: number }) => <span className="stat-note">{t("desde")} {day(at)}</span>;

const OFF = {
	metrics: { title: t("Este app ainda não guarda números"), line: "blokctl obs add metrics --backend blok" },
	logs: { title: t("Este app ainda não guarda logs"), line: "blokctl obs add logging --backend blok" },
	alerts: { title: t("Este app ainda não avisa ninguém"), line: t("blokctl obs add alerting --backend blok --notify mail:voce@exemplo.com") },
};

/** Why there is nothing to see: the app does not keep it yet, or reading it failed. Inside a panel, it is the panel that keeps the lines. */
export function Missing({ what, error, retry }: { what: keyof typeof OFF; error: unknown; retry: () => void }) {
	const inPanel = !!useAbout().data?.ticketsFrom;
	if (isAway(error)) {
		return (
			<div className="page-mid">
				<Empty title={t("O app não está rodando")} action={<Button onClick={retry}>{t("Tentar de novo")}</Button>} />
			</div>
		);
	}
	if (!isOff(error)) return <Trouble error={error} retry={retry} />;
	return (
		<div className="page-mid">
			<Empty title={OFF[what].title} action={inPanel && what === "logs" ? undefined : <Command line={OFF[what].line} />} />
		</div>
	);
}
