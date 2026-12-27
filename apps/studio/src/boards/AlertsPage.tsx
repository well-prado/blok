import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useCan } from "@/api/hooks";
import { type AlertView, type Silence, observe, useSilence } from "@/api/observe";
import { Button, type Column, Empty, MenuItem, Mono, type Place, Popover, type RunLook, Skeleton, Status, Table, below } from "@/ds";
import { useNow } from "@/lib/clock";
import { duration } from "@/lib/format";
import { split } from "@/lib/names";
import { Header, Page } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { BoardBar, Missing } from "./parts";
import { unitText } from "./series";

const COLUMNS: Column[] = [
	{ name: "Alerta", width: "minmax(220px, 1.3fr)" },
	{ name: "Agora", width: "minmax(130px, .7fr)" },
	{ name: "O que houve", width: "minmax(220px, 1.6fr)" },
	{ name: "", width: "130px", align: "right" },
];

/** What the rules `blokctl obs add alerting` writes are about, for a person. */
const KNOWN: Record<string, string> = {
	BlokWorkflowErrorRate: "Muitas falhas",
	BlokWorkflowP99Latency: "Workflow lento",
	BlokStepP99Latency: "Bloco lento",
	BlokStepRetries: "Muitas tentativas",
	BlokJournalDown: "Banco fora do ar",
	BlokJournalLag: "Execuções atrasadas",
	BlokOrphanedRuns: "Execuções abandonadas",
	BlokStuckRunningRun: "Execução presa",
	BlokDurableRunsRetrying: "Muitas execuções tentando",
	BlokTargetDown: "App fora do ar",
	BlokDbPoolSaturated: "Banco sem conexão livre",
	BlokSqlP99Latency: "Banco lento",
	BlokRunHistoryLost: "Histórico perdido",
	BlokTraceWriterBacklog: "Histórico atrasado",
	BlokOtlpSpansLost: "Rastros perdidos",
};

const LOOK: Record<AlertView["status"], RunLook> = { firing: "stuck", pending: "retry", silenced: "off", resolved: "ok" };
const ORDER: AlertView["status"][] = ["firing", "pending", "silenced", "resolved"];

export const titleOf = (alert: AlertView) => {
	const name = alert.labels.alertname ?? alert.rule.split("/").pop() ?? alert.rule;
	return KNOWN[name] ?? name.replace(/^Blok/, "").replace(/([a-z])([A-Z])/g, "$1 $2");
};

/** What the rule says, without the workflow's id: the line already has its name. */
const whyOf = ({ annotations: { summary }, labels: { workflow } }: AlertView) => (workflow && summary?.startsWith(`${workflow}: `) ? summary.slice(workflow.length + 2) : summary);

const DAY = new Intl.DateTimeFormat("pt-BR", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
const TIME = new Intl.DateTimeFormat("pt-BR", { hour: "2-digit", minute: "2-digit" });
const until = (at: number) => (at - Date.now() < 86_400_000 ? TIME.format(at) : DAY.format(at));

const HOURS = [
	{ hours: 1, text: "Por 1 hora" },
	{ hours: 4, text: "Por 4 horas" },
	{ hours: 24, text: "Por 1 dia" },
];

/**
 * What is wrong first, then what is quiet. A silence nobody asks about right now is a line too, or there would
 * be no way to end it.
 */
export function shown(alerts: AlertView[], silences: Silence[]): AlertView[] {
	const views = alerts.map((alert) => (alert.silencedBy.length && alert.status !== "resolved" ? { ...alert, status: "silenced" as const } : alert));
	const seen = new Set(views.flatMap((alert) => (alert.status === "silenced" ? alert.silencedBy : [])));
	const quiet = silences
		.filter((one) => one.state === "active" && !seen.has(one.id))
		.map((one): AlertView => {
			const labels = Object.fromEntries(one.matchers.map(({ name, value }) => [name, value]));
			return { rule: labels.alertname ?? one.id, status: "silenced", labels, annotations: {}, value: null, activeAt: 0, silencedBy: [one.id] };
		});
	const muted = new Set(quiet.map((one) => JSON.stringify(Object.entries(one.labels).sort())));
	const rest = views.filter((alert) => alert.status === "firing" || !muted.has(JSON.stringify(Object.entries(alert.labels).sort())));
	return [...rest, ...quiet].sort((a, b) => ORDER.indexOf(a.status) - ORDER.indexOf(b.status) || b.activeAt - a.activeAt);
}

export function AlertsPage() {
	const alerts = useQuery(observe.alerts());
	const silences = useQuery(observe.silences()).data ?? [];
	const now = useNow(10_000);
	const can = useCan();
	const rows = shown(alerts.data?.alerts ?? [], silences);
	return (
		<Page label="Alertas">
			<Header title="Painéis" />
			<div className="page-body scr">
				<BoardBar at="/panels/alerts" />
				{alerts.isError && !alerts.data ? (
					<Missing what="alerts" error={alerts.error} retry={alerts.refetch} />
				) : alerts.isPending ? (
					<section className="gp runs-list" aria-busy="true">
						{[160, 210, 130].map((width) => (
							<div key={width} className="tr" style={{ gridTemplateColumns: "1.3fr .7fr 1.6fr", minHeight: 52 }}>
								<Skeleton width={width} />
								<Skeleton width={70} />
								<Skeleton width={width + 60} />
							</div>
						))}
					</section>
				) : rows.length ? (
					<section className="gp runs-list alert-lines">
						<Table
							label="Alertas"
							columns={COLUMNS}
							minWidth={760}
							rows={rows.map((alert) => ({
								key: `${alert.rule}:${alert.status === "silenced" ? alert.silencedBy : ""}:${JSON.stringify(alert.labels)}`,
								selected: alert.status === "firing",
								cells: [
									<Status key="name" look={LOOK[alert.status]}>
										{titleOf(alert)}
										{alert.labels.workflow && <span style={{ color: "var(--t3)" }}>{split(alert.labels.workflow).name}</span>}
									</Status>,
									<span key="now" style={{ color: `var(--${alert.status === "firing" ? "rtxt" : "t2"})` }}>
										{said(alert, silences, now)}
									</span>,
									<span key="why" title={alert.annotations.description ?? alert.annotations.summary} style={{ color: "var(--t2)" }}>
										{whyOf(alert) ?? (alert.value !== null && <Mono>{unitText(alert.value)}</Mono>)}
									</span>,
									can.operate && alert.status !== "resolved" ? <Quiet key="quiet" alert={alert} /> : "",
								],
							}))}
						/>
					</section>
				) : (
					<div className="page-mid">
						<Empty shape="hbb" state="ok" title="Tudo certo" />
					</div>
				)}
			</div>
		</Page>
	);
}

function said(alert: AlertView, silences: Silence[], now: number): string {
	if (alert.status === "silenced") {
		const ends = Math.max(0, ...silences.filter((one) => alert.silencedBy.includes(one.id)).map((one) => one.endsAt));
		return ends ? `silêncio até ${until(ends)}` : "silêncio";
	}
	if (alert.status === "resolved") return "passou";
	return `há ${duration(Math.max(1000, now - (alert.firedAt ?? alert.activeAt)))}`;
}

function Quiet({ alert }: { alert: AlertView }) {
	const [at, setAt] = useState<Place | null>(null);
	const say = useSay();
	const silence = useSilence();
	const send = (ask: Parameters<typeof silence.mutate>[0], done: string) => {
		setAt(null);
		silence.mutate(ask, { onSuccess: () => say({ text: done }), onError: (error) => say({ text: error.message, color: "red" }) });
	};
	if (alert.status === "silenced") {
		return (
			<Button compact variant="secondary" icon="bell" disabled={silence.isPending} onClick={() => send({ end: alert.silencedBy }, "Avisa de novo")}>
				Avisar
			</Button>
		);
	}
	return (
		<>
			<Button compact variant="secondary" icon="bell" selected={!!at} disabled={silence.isPending} onClick={(event) => setAt(at ? null : below(event.currentTarget, 160, "right"))}>
				Silenciar
			</Button>
			{at && (
				<Popover label="Silenciar" at={at} width={160} onClose={() => setAt(null)}>
					{HOURS.map(({ hours, text }) => (
						<MenuItem key={hours} onClick={() => send({ labels: alert.labels, hours }, "Alerta em silêncio")}>
							{text}
						</MenuItem>
					))}
				</Popover>
			)}
		</>
	);
}
