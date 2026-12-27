import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useCan } from "@/api/hooks";
import { planQueries } from "@/api/plans";
import { type AlertView, type Silence, observe, useSilence } from "@/api/observe";
import { readJson } from "@/blocks/write";
import { Button, type Column, Empty, MenuItem, Mono, type Place, Popover, type RunLook, Skeleton, Status, Table, below } from "@/ds";
import { useNow } from "@/lib/clock";
import { duration } from "@/lib/format";
import { LOCALE, t } from "@/lib/lang";
import { split } from "@/lib/names";
import { Header, Page } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { AlertDialog } from "./AlertDialog";
import { workflowIn } from "./measures";
import { BoardBar, Missing } from "./parts";
import { type Line, type RuleFile, linesOf, targetText, titleOf, whenOf } from "./rules";
import { unitText } from "./series";

const RULES = "alerts/rules.json";

const COLUMNS: Column[] = [
	{ name: t("Alerta"), width: "minmax(220px, 1.3fr)" },
	{ name: t("Agora"), width: "minmax(150px, .9fr)" },
	{ name: t("Avisa quando"), width: "minmax(170px, 1fr)" },
	{ name: t("Quem recebe"), width: "minmax(140px, .9fr)" },
	{ name: "", width: "160px", align: "right" },
];

/** Without the file of the rules, only what is wrong is known. */
const BARE: Column[] = [
	{ name: t("Alerta"), width: "minmax(220px, 1.3fr)" },
	{ name: t("Agora"), width: "minmax(130px, .7fr)" },
	{ name: t("O que houve"), width: "minmax(220px, 1.6fr)" },
	{ name: "", width: "130px", align: "right" },
];

const LOOK: Record<AlertView["status"], RunLook> = { firing: "stuck", pending: "retry", silenced: "off", resolved: "ok" };
const ORDER: AlertView["status"][] = ["firing", "pending", "silenced", "resolved"];

const nameIn = (alert: AlertView) => titleOf(alert.labels.alertname ?? alert.rule.split("/").pop() ?? alert.rule, alert.annotations);

/** What the rule says, without the workflow's id: the line already has its name. */
const whyOf = ({ annotations: { summary }, labels: { workflow } }: AlertView) => (workflow && summary?.startsWith(`${workflow}: `) ? summary.slice(workflow.length + 2) : summary);

const DAY = new Intl.DateTimeFormat(LOCALE, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
const TIME = new Intl.DateTimeFormat(LOCALE, { hour: "2-digit", minute: "2-digit" });
const until = (at: number) => (at - Date.now() < 86_400_000 ? TIME.format(at) : DAY.format(at));

const HOURS = [
	{ hours: 1, text: t("Por 1 hora") },
	{ hours: 4, text: t("Por 4 horas") },
	{ hours: 24, text: t("Por 1 dia") },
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
	const source = useQuery({ ...planQueries.source(RULES), retry: false }).data;
	const file = readJson<RuleFile>(source?.text);
	const [open, setOpen] = useState<Line | "new">();
	const rows = linesOf(file, shown(alerts.data?.alerts ?? [], silences));
	return (
		<Page label={t("Alertas")}>
			<Header title={t("Painéis")} />
			<div className="page-body scr">
				<BoardBar at="/panels/alerts">
					{can.build && file && !alerts.isError && (
						<Button variant="primary" icon="plus" onClick={() => setOpen("new")}>
							{t("Novo alerta")}
						</Button>
					)}
				</BoardBar>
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
							label={t("Alertas")}
							columns={file ? COLUMNS : BARE}
							minWidth={file ? 940 : 760}
							rows={rows.map((line) => {
								const { alert, rule } = line;
								const workflow = alert?.labels.workflow ?? (rule && workflowIn(rule.expr));
								const quiet = can.operate && alert && alert.status !== "resolved" && <Quiet alert={alert} />;
								return {
									key: line.key,
									selected: alert?.status === "firing",
									cells: [
										<Status key="name" look={alert ? LOOK[alert.status] : "ok"}>
											{rule ? titleOf(rule.alert, rule.annotations) : alert && nameIn(alert)}
											{workflow && <span style={{ color: "var(--t3)" }}>{split(workflow).name}</span>}
										</Status>,
										<span key="now" title={alert && whyOf(alert)} style={{ color: `var(--${alert?.status === "firing" ? "rtxt" : "t2"})` }}>
											{alert ? said(alert, silences, now) : t("tudo certo")}
										</span>,
										...(file
											? [
													<span key="when" style={{ color: "var(--t2)" }}>
														{rule && whenOf(rule)}
													</span>,
													<span key="who" style={{ color: `var(--${line.notify.length ? "t2" : "t3"})` }}>
														{rule && (line.notify.map(targetText).join(", ") || t("ninguém"))}
													</span>,
													<span key="do" className="row-do">
														{quiet}
														{can.build && line.at && <Button compact icon="edit" label={t("Mudar {name}", { name: titleOf(rule?.alert ?? "", rule?.annotations) })} onClick={() => setOpen(line)} />}
													</span>,
												]
											: [
													<span key="why" title={alert?.annotations.description ?? alert?.annotations.summary} style={{ color: "var(--t2)" }}>
														{alert && (whyOf(alert) ?? (alert.value !== null && <Mono>{unitText(alert.value)}</Mono>))}
													</span>,
													quiet || "",
												]),
									],
								};
							})}
						/>
					</section>
				) : (
					<div className="page-mid">
						<Empty shape="hbb" state="ok" title={t("Tudo certo")} />
					</div>
				)}
			</div>
			{open && file && source && <AlertDialog source={source} file={file} line={open === "new" ? undefined : open} onClose={() => setOpen(undefined)} />}
		</Page>
	);
}

function said(alert: AlertView, silences: Silence[], now: number): string {
	if (alert.status === "silenced") {
		const ends = Math.max(0, ...silences.filter((one) => alert.silencedBy.includes(one.id)).map((one) => one.endsAt));
		return ends ? t("silêncio até {time}", { time: until(ends) }) : t("silêncio");
	}
	if (alert.status === "resolved") return t("passou");
	return t("há {time}", { time: duration(Math.max(1000, now - (alert.firedAt ?? alert.activeAt))) });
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
			<Button compact variant="secondary" icon="bell" disabled={silence.isPending} onClick={() => send({ end: alert.silencedBy }, t("Avisa de novo"))}>
				{t("Avisar")}
			</Button>
		);
	}
	return (
		<>
			<Button compact variant="secondary" icon="bell" selected={!!at} disabled={silence.isPending} onClick={(event) => setAt(at ? null : below(event.currentTarget, 160, "right"))}>
				{t("Silenciar")}
			</Button>
			{at && (
				<Popover label={t("Silenciar")} at={at} width={160} onClose={() => setAt(null)}>
					{HOURS.map(({ hours, text }) => (
						<MenuItem key={hours} onClick={() => send({ labels: alert.labels, hours }, t("Alerta em silêncio"))}>
							{text}
						</MenuItem>
					))}
				</Popover>
			)}
		</>
	);
}
