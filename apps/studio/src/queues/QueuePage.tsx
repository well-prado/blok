import { useNavigate } from "@tanstack/react-router";
import { useCan } from "@/api/hooks";
import { Button, Code, type Column, Empty, Mono, Panel, Pieces, Skeleton, Status, Table } from "@/ds";
import { useNow } from "@/lib/clock";
import { ago, moment } from "@/lib/format";
import { t } from "@/lib/lang";
import { Header, Page, Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { DEAD_MOST, type DeadLetter, useDeadLetters, useQueues, useRetry } from "./api";
import { Numbers, pilesOf } from "./QueuesPage";
import { deadWords, hasName, jobName } from "./words";
import "./queues.css";

const COLUMNS: Column[] = [
	{ name: t("Trabalho"), width: "minmax(160px, 1fr)" },
	{ name: t("Erro"), width: "minmax(160px, 1.4fr)" },
	{ name: t("Tentativas"), width: "90px", align: "right" },
	{ name: t("Morreu"), width: "90px", align: "right" },
	{ name: "", width: "120px", align: "right" },
];

/** One queue and what died in it. */
export function QueuePage({ name, letter }: { name: string; letter?: string }) {
	const queues = useQueues();
	const dead = useDeadLetters(name);
	const retry = useRetry(name);
	const can = useCan();
	const say = useSay();
	const now = useNow(10_000);
	const queue = queues.data?.find((one) => one.queue === name);
	const letters = dead.data ?? [];
	const open = letters.find((one) => one.id === letter) ?? letters[0];
	const many = Math.max(queue?.dead ?? 0, letters.length);

	const again = (which: { ids: string[] } | { all: true }) =>
		retry.mutate(which, { onSuccess: () => say({ text: "all" in which ? t("Rodando todos de novo") : t("Rodando de novo") }), onError: (error) => say({ text: error.message, color: "red" }) });

	const rows = letters.map((one) => ({
		key: one.id,
		selected: one.id === open?.id,
		link: { to: "/queues/$name", params: { name }, search: { letter: one.id } } as const,
		cells: [
			<span key="job" title={one.id}>
				<Mono color="t1">{jobName(one)}</Mono>
			</span>,
			<span key="error" title={one.error?.code}>
				<Mono color="rtxt">{one.error?.message ?? one.error?.code ?? t("sem erro guardado")}</Mono>
			</span>,
			<Mono key="tries">{one.attempts}</Mono>,
			<span key="when" title={moment(one.deadAtMs)}>
				<Mono color="t3">{ago(one.deadAtMs, now)}</Mono>
			</span>,
			can.operate && (
				<Button
					key="again"
					compact
					variant="secondary"
					icon="refresh"
					disabled={retry.isPending}
					onClick={(event) => {
						event.preventDefault();
						event.stopPropagation();
						again({ ids: [one.id] });
					}}
				>
					{t("De novo")}
				</Button>
			),
		],
	}));

	const missing = queues.data && !queue;
	return (
		<Page label={t("Fila {name}", { name })}>
			<Header path={[t("Filas")]} title={name} />
			<div className="page-body scr">
				{(dead.isError && !dead.data) || (queues.isError && !queues.data) ? (
					<Trouble error={dead.error ?? queues.error} retry={() => Promise.all([dead.refetch(), queues.refetch()])} shape="qbb" />
				) : missing ? (
					<div className="page-mid">
						<Empty shape="qbb" title={t("Esta fila não existe")} />
					</div>
				) : (
					<>
						<div className="bar">
							{queue ? <Status look={many ? "fail" : "ok"}>{many ? deadWords(many) : t("Nenhum morto")}</Status> : <Skeleton width={90} />}
							<span style={{ flex: 1 }} />
							{can.operate && letters.length > 0 && (
								<Button variant="primary" icon="refresh" disabled={retry.isPending} onClick={() => again({ all: true })}>
									{t("Rodar todos de novo")}
								</Button>
							)}
						</div>
						{queue && (
							<section className="gp qu-card">
								<Pieces piles={pilesOf(queue)} room={120} />
								<Numbers queue={queue} />
							</section>
						)}
						{letters.length > 0 && (
							<section className="gp runs-list">
								<Table label={t("Mortos")} columns={COLUMNS} rows={rows} minWidth={760} />
								{many > DEAD_MOST && <p className="qu-more">{t("Os")} {DEAD_MOST} {t("mais novos")}</p>}
							</section>
						)}
						{open && <Letter letter={open} />}
					</>
				)}
			</div>
		</Page>
	);
}

/** What the job carries, as it was queued. */
function Letter({ letter }: { letter: DeadLetter }) {
	const go = useNavigate();
	const lines = (JSON.stringify(letter.payload, null, 2) ?? "null").split("\n").map((text) => ({ text }));
	return (
		<Panel
			title={hasName(letter) ? letter.id : t("Dados")}
			right={
				<Button compact variant="secondary" icon="play" onClick={() => go({ to: "/runs/$id", params: { id: letter.runId } })}>
					{t("Ver execução")}
				</Button>
			}
		>
			<Code lines={lines} />
		</Panel>
	);
}
