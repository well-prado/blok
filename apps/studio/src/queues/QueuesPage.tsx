import { Link } from "@tanstack/react-router";
import { useMemo, useState } from "react";
import { useKnown } from "@/api/known";
import { shapeOf } from "@/canvas/silhouette";
import { Button, Empty, Mono, Pieces, Search, Silhouette, Skeleton, type Tone } from "@/ds";
import { count } from "@/lib/format";
import { Trouble } from "@/shell/Page";
import { type Queue, useQueues } from "./api";
import { Places } from "./Places";

export function QueuesPage() {
	const list = useQueues();
	const [words, setWords] = useState("");
	const all = list.data ?? [];
	const known = useKnown(useMemo(() => all.flatMap((queue) => queue.consumers[0] ?? []), [all]));
	const typed = words.trim().toLowerCase();
	const shown = all.filter((one) => one.queue.toLowerCase().includes(typed));
	return (
		<Places at="/queues" right={all.length > 0 && <Search value={words} onChange={setWords} placeholder="Buscar fila" />}>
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
					<Empty shape="qbb" title={all.length ? "Nenhuma fila com esse nome" : "Nenhuma fila"} action={all.length ? <Button onClick={() => setWords("")}>Limpar busca</Button> : undefined} />
				</div>
			)}
		</Places>
	);
}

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
			<Amount value={queue.running} word="rodando" color="gtxt" />
			<Amount value={queue.ready} word={queue.ready === 1 ? "pronto" : "prontos"} />
			<Amount value={queue.delayed} word="para depois" />
			<Amount value={queue.dead} word={queue.dead === 1 ? "morto" : "mortos"} color={queue.dead ? "rtxt" : "t1"} />
			{rate != null && <Amount value={rate} word="por minuto" />}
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
