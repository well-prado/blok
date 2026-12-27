import { useNavigate } from "@tanstack/react-router";
import { useMemo, useState } from "react";
import { ApiError } from "@/api/client";
import { useCan, useRunAction } from "@/api/hooks";
import type { Run, RunStep } from "@/api/types";
import { isOpen } from "@/canvas/silhouette";
import { Button, Dialog, Input } from "@/ds";
import { t } from "@/lib/lang";
import { useSay } from "@/shell/Toasts";

export const runName = (run: { number?: number | null; id: string }) => (run.number ? t("nº {number}", { number: run.number }) : run.id.slice(-8));

type Asking = "cancel" | "abandon" | "signal" | "fill";

/** What a person may do with this run, by its state. */
export function RunActions({ run, steps, before }: { run: Run; steps: RunStep[]; before?: string }) {
	const can = useCan();
	const act = useRunAction(run.id);
	const say = useSay();
	const go = useNavigate();
	const [asking, setAsking] = useState<Asking | null>(null);
	const [missing, setMissing] = useState<string[]>([]);
	// One key while the run is on the page: pressing twice does not run it twice.
	const [turn, setTurn] = useState(1);
	const waits = steps.find((step) => step.state === "waiting" && step.event);
	const failed = (error: unknown) => say({ text: error instanceof Error ? error.message : t("Não deu certo"), color: "red" });

	// The answer of a resumed run is the run's own, so its old error comes back when it stays as it was.
	const again = (error: unknown) => (error instanceof ApiError && error.status > 0 ? say({ text: run.status === "stuck" ? t("Ainda não desfez") : t("Falhou de novo"), color: "red" }) : failed(error));

	const rerun = (fill?: Record<string, unknown>) =>
		act.mutate(
			{ do: "rerun", fill, key: `studio:${run.id}:${turn}` },
			{
				onSuccess: (answer) => {
					setAsking(null);
					setTurn(turn + 1);
					go({ to: "/w/$", params: { _splat: run.workflow }, search: { view: "runs", run: answer.runId } });
				},
				onError: (error) => {
					const lacks = error instanceof ApiError ? missingOf(error.body) : [];
					if (!lacks.length) return failed(error);
					setMissing(lacks);
					setAsking("fill");
				},
			},
		);

	const trace = <Button compact icon="bars" label={t("Ver o rastro")} onClick={() => go({ to: "/runs/$id/trace", params: { id: run.id } })} />;
	if (!can.operate) return trace;
	const busy = act.isPending;
	const open = isOpen(run.status);
	return (
		<span className="bar" style={{ flexWrap: "nowrap" }}>
			{waits?.event && (
				<Button compact variant="secondary" icon="bolt" onClick={() => setAsking("signal")}>
					{t("Enviar evento")}
				</Button>
			)}
			{(run.status === "retrying" || run.status === "stuck") && (
				<Button compact variant="secondary" icon={run.status === "stuck" ? "undo" : "refresh"} disabled={busy} onClick={() => act.mutate({ do: "resume" }, { onError: again })}>
					{run.status === "stuck" ? t("Tentar desfazer") : t("Tentar já")}
				</Button>
			)}
			{open && run.durable && (
				<Button compact variant="danger" icon="x" onClick={() => setAsking("cancel")}>
					{t("Parar")}
				</Button>
			)}
			{run.status === "stuck" && (
				<Button compact variant="danger" icon="x" onClick={() => setAsking("abandon")}>
					{t("Abandonar")}
				</Button>
			)}
			{!open && run.durable && run.status !== "stuck" && (
				<Button compact variant="secondary" icon="refresh" disabled={busy} onClick={() => rerun()}>
					{t("Rodar de novo")}
				</Button>
			)}
			{!open && before && (
				<Button compact variant="secondary" icon="copy" onClick={() => go({ to: "/runs/compare", search: { a: run.id, b: before } })}>
					{t("Comparar")}
				</Button>
			)}
			{trace}
			{asking === "signal" && waits?.event && (
				<SendEvent
					event={waits.event}
					busy={busy}
					onClose={() => setAsking(null)}
					onSend={(payload) =>
						act.mutate(
							{ do: "signal", name: waits.event ?? "", payload },
							{
								onSuccess: () => {
									setAsking(null);
									say({ text: t("Evento enviado") });
								},
								onError: failed,
							},
						)
					}
				/>
			)}
			{(asking === "cancel" || asking === "abandon") && (
				<Why
					title={t("{what} a {name}?", { what: asking === "cancel" ? t("Parar") : t("Abandonar"), name: runName(run) })}
					text={asking === "cancel" ? t("O que já foi feito é desfeito.") : t("O que não foi desfeito fica como está.")}
					action={asking === "cancel" ? t("Parar") : t("Abandonar")}
					busy={busy}
					onClose={() => setAsking(null)}
					onSend={(reason) => act.mutate({ do: asking, reason }, { onSuccess: () => setAsking(null), onError: failed })}
				/>
			)}
			{asking === "fill" && <Fill title={t("Rodar a {name} de novo", { name: runName(run) })} missing={missing} busy={busy} onClose={() => setAsking(null)} onSend={rerun} />}
		</span>
	);
}

/** The places of the request that a secret left empty: `/body/password`. */
function missingOf(body: Record<string, unknown>): string[] {
	const list = body.missing ?? (body.details as Record<string, unknown> | undefined)?.missing;
	return Array.isArray(list) ? list.filter((one): one is string => typeof one === "string") : [];
}

function Why(p: { title: string; text: string; action: string; busy: boolean; onClose: () => void; onSend: (reason: string) => void }) {
	const [reason, setReason] = useState("");
	const send = () => reason.trim() && p.onSend(reason.trim());
	return (
		<Dialog
			title={p.title}
			onClose={p.onClose}
			onSubmit={send}
			actions={
				<>
					<Button onClick={p.onClose}>{t("Cancelar")}</Button>
					<Button submit variant="danger" disabled={p.busy || !reason.trim()}>
						{p.action}
					</Button>
				</>
			}
		>
			<p style={{ paddingBottom: 14 }}>{p.text}</p>
			<Input label={t("Motivo")} value={reason} onChange={setReason} mono={false} autoFocus />
		</Dialog>
	);
}

function SendEvent(p: { event: string; busy: boolean; onClose: () => void; onSend: (payload: unknown) => void }) {
	const [text, setText] = useState("{}");
	const read = useMemo(() => {
		try {
			return { payload: JSON.parse(text || "null") as unknown };
		} catch {
			return null;
		}
	}, [text]);
	return (
		<Dialog
			title={t("Enviar {event}", { event: p.event })}
			onClose={p.onClose}
			onSubmit={() => read && p.onSend(read.payload)}
			actions={
				<>
					<Button onClick={p.onClose}>{t("Cancelar")}</Button>
					<Button submit variant="primary" disabled={p.busy || !read}>
						{t("Enviar")}
					</Button>
				</>
			}
		>
			<Input label={t("Dados em JSON")} value={text} onChange={setText} multiline autoFocus error={read ? undefined : t("Isto não é JSON")} />
		</Dialog>
	);
}

function Fill(p: { title: string; missing: string[]; busy: boolean; onClose: () => void; onSend: (fill: Record<string, unknown>) => void }) {
	const [values, setValues] = useState<Record<string, string>>({});
	const whole = p.missing.every((name) => values[name]);
	return (
		<Dialog
			title={p.title}
			onClose={p.onClose}
			onSubmit={() => whole && p.onSend(values)}
			actions={
				<>
					<Button onClick={p.onClose}>{t("Cancelar")}</Button>
					<Button submit variant="primary" disabled={p.busy || !whole}>
						{t("Rodar")}
					</Button>
				</>
			}
		>
			<p style={{ paddingBottom: 14 }}>{t("O app não guarda segredos. Preencha de novo:")}</p>
			<div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
				{p.missing.map((name, index) => (
					<Input key={name} label={name} type="password" value={values[name] ?? ""} onChange={(value) => setValues({ ...values, [name]: value })} autoFocus={index === 0} />
				))}
			</div>
		</Dialog>
	);
}
