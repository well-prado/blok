import { Link } from "@tanstack/react-router";
import { useMemo, useState } from "react";
import { useKnown } from "@/api/known";
import { shapeOf } from "@/canvas/silhouette";
import { Button, Empty, Mono, Pieces, Search, Silhouette, Skeleton, Status, type Tone } from "@/ds";
import { count } from "@/lib/format";
import { t } from "@/lib/lang";
import { useSettings } from "@/settings/api";
import { Trouble } from "@/shell/Page";
import { type Queue, useQueues } from "./api";
import { Places } from "./Places";

export function QueuesPage() {
	const list = useQueues();
	const idle = useSettings().data?.workers === false;
	const [words, setWords] = useState("");
	const all = list.data ?? [];
	const known = useKnown(useMemo(() => all.flatMap((queue) => queue.consumers[0] ?? []), [all]));
	const typed = words.trim().toLowerCase();
	const shown = all.filter((one) => one.queue.toLowerCase().includes(typed)).toSorted((a, b) => rank(a) - rank(b));
	return (
		<Places at="/queues" right={
				all.length > 0 && (
					<>
						{idle && <Status look="off">{t("Não rodam aqui")}</Status>}
						<Search value={words} onChange={setWords} placeholder={t("Buscar fila")} />
					</>
				)
			}>
			{list.isError && !list.data ? (
				<Trouble error={list.error} retry={list.refetch} shape="qbb" />
			) : list.isPending ? (
				<div className="qu-grid" aria-busy="true">
					{[1, 2, 3, 4].map((one) => (
						<Skeleton key={one} width="100%" height={202} radius={20} />
					))}
				</div>
			) : shown.length ? (
				<div className="qu-grid">
					{shown.map((queue) => {
						const workflow = known.get(queue.consumers[0] ?? "");
						return <Card key={queue.queue} queue={queue} shape={workflow ? shapeOf(workflow.info, workflow.entries) : "q"} />;
					})}
				</div>
			) : (
				<div className="page-mid">
					<Empty shape="qbb" title={all.length ? t("Nenhuma fila com esse nome") : t("Nenhuma fila")} action={all.length ? <Button onClick={() => setWords("")}>{t("Limpar busca")}</Button> : undefined} />
				</div>
			)}
		</Places>
	);
}

/** The queues with dead jobs first, then the ones with work, then the empty ones. */
const rank = (queue: Queue) => (queue.dead ? 0 : queue.running + queue.ready + queue.delayed ? 1 : 2);

export const pilesOf = (queue: Queue) => [
	{ color: "green" as Tone, many: queue.running },
	{ color: "mb" as Tone, many: queue.ready },
	{ color: "red" as Tone, many: queue.dead },
];

function Card({ queue, shape }: { queue: Queue; shape: string }) {
	return (
		<Link to="/queues/$name" params={{ name: queue.queue }} search={{ letter: undefined }} className="gp hit qu-card">
			<span className="qu-top">
				<span className="cut">{queue.queue}</span>
				<Silhouette shape={shape} state={queue.running ? "run" : undefined} at={0} />
			</span>
			<Pieces piles={pilesOf(queue)} />
			<Numbers queue={queue} />
		</Link>
	);
}

export function Numbers({ queue }: { queue: Queue }) {
	const rate = queue.rate && Math.round(queue.rate.perMinute * 10) / 10;
	return (
		<span className="qu-numbers">
			<Amount value={queue.running} word={t("rodando")} color="gtxt" />
			<Amount value={queue.ready} word={queue.ready === 1 ? t("pronto") : t("prontos")} />
			<Amount value={queue.delayed} word={t("para depois")} />
			<Amount value={queue.dead} word={queue.dead === 1 ? t("morto") : t("mortos")} color={queue.dead ? "rtxt" : "t1"} />
			{rate != null && <Amount value={rate} word={t("por minuto")} />}
		</span>
	);
}

function Amount({ value, word, color = "t1" }: { value: number; word: string; color?: Tone }) {
	return (
		<span>
			<Mono size={16} color={color}>
				{count(value)}
			</Mono>
			<br />
			{word}
		</span>
	);
}
