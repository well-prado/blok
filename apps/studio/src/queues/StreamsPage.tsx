import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { useCan } from "@/api/hooks";
import { Button, Dialog, Empty, Input, KeyValue, Mono, Panel, Progress, Search, Select, Skeleton } from "@/ds";
import { count } from "@/lib/format";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { type Stream, type StreamGroup, useMove, useMovePlan, useStreams } from "./api";
import { type Where, moveTo } from "./move";
import { Places } from "./Places";
import { progressOf } from "./words";

export function StreamsPage() {
	const list = useStreams();
	const can = useCan();
	const [words, setWords] = useState("");
	const [moving, setMoving] = useState<Stream | null>(null);
	const all = list.data ?? [];
	const typed = words.trim().toLowerCase();
	const shown = all.filter((one) => one.stream.toLowerCase().includes(typed) || one.groups.some((group) => group.group.toLowerCase().includes(typed)));
	return (
		<Places at="/streams" right={all.length > 0 && <Search value={words} onChange={setWords} placeholder={t("Buscar stream")} />}>
			{list.isError && !list.data ? (
				<Trouble error={list.error} retry={list.refetch} shape="hbb" />
			) : list.isPending ? (
				[1, 2].map((one) => <Skeleton key={one} width="100%" height={168} radius={20} />)
			) : shown.length ? (
				shown.map((stream) => (
					<Panel
						key={stream.stream}
						title={stream.stream}
						right={
							can.operate &&
							stream.groups.some((group) => group.partitions.length) && (
								<Button compact variant="secondary" icon="undo" onClick={() => setMoving(stream)}>
									{t("Voltar no tempo")}
								</Button>
							)
						}
					>
						{stream.groups.length ? stream.groups.map((group) => <Group key={group.group} group={group} />) : <p className="qu-more">{t("Ninguém lê.")} {count(stream.records)} {t("guardados")}</p>}
					</Panel>
				))
			) : (
				<div className="page-mid">
					<Empty shape="hbb" title={all.length ? t("Nenhum stream com esse nome") : t("Nenhum stream")} action={all.length ? <Button onClick={() => setWords("")}>{t("Limpar busca")}</Button> : undefined} />
				</div>
			)}
			{moving && <Move stream={moving} onClose={() => setMoving(null)} />}
		</Places>
	);
}

function Group({ group }: { group: StreamGroup }) {
	const { offset, percent, word, color, why, runId } = progressOf(group);
	const state = (
		<Mono color={color === "red" ? "rtxt" : "t3"}>
			{word}
		</Mono>
	);
	return (
		<div className="tr qu-group">
			{group.workflow ? (
				<Link to="/w/$" params={{ _splat: group.workflow }} className="cut quiet-link" title={split(group.workflow).name}>
					{group.group}
				</Link>
			) : (
				<span className="cut">{group.group}</span>
			)}
			<Progress percent={percent} color={color} label={t("{group} leu", { group: group.group })} />
			<span style={{ textAlign: "right" }}>
				<Mono>{count(offset)}</Mono>
			</span>
			<span style={{ textAlign: "right" }} title={why}>
				{runId ? (
					<Link to="/runs/$id" params={{ id: runId }} className="quiet-link">
						{state}
					</Link>
				) : (
					state
				)}
			</span>
		</div>
	);
}

const WHERE: { value: Where; text: string }[] = [
	{ value: "earliest", text: t("Do começo") },
	{ value: "time", text: t("De um momento") },
	{ value: "offset", text: t("De um número") },
	{ value: "latest", text: t("Só do que chegar") },
];

const pad = (value: number) => String(value).padStart(2, "0");
/** An hour ago, as the field of a date writes it. */
function hourAgo() {
	const at = new Date(Date.now() - 3_600_000);
	return `${at.getFullYear()}-${pad(at.getMonth() + 1)}-${pad(at.getDate())}T${pad(at.getHours())}:${pad(at.getMinutes())}`;
}

/** Puts a group somewhere else in the stream. What that does is said before it is done. */
function Move({ stream, onClose }: { stream: Stream; onClose: () => void }) {
	const groups = stream.groups.filter((one) => one.partitions.length);
	const [group, setGroup] = useState((groups.find((one) => one.partitions.some((part) => part.error)) ?? groups[0])?.group ?? "");
	const [where, setWhere] = useState<Where>("earliest");
	const [time, setTime] = useState(hourAgo);
	const [offset, setOffset] = useState("0");
	const parts = groups.find((one) => one.group === group)?.partitions ?? [];
	// The one that stopped, else the one with the most records.
	const first = parts.find((part) => part.error) ?? parts.toSorted((a, b) => b.head - a.head)[0];
	const [chosen, setChosen] = useState<number | null>(null);
	const partition = chosen ?? first?.partition ?? 0;
	const to = moveTo(where, time, offset, partition);
	const plan = useMovePlan(stream.stream, group, to);
	const move = useMove(stream.stream, group);
	const say = useSay();
	const send = () =>
		to &&
		move.mutate(to, {
			onSuccess: ({ again }) => {
				say({ text: again ? t("{count} rodando de novo", { count: count(again) }) : t("{group} mudou de lugar", { group }) });
				onClose();
			},
			onError: (error) => say({ text: error.message, color: "red" }),
		});
	const error = plan.error && (plan.error.code === "offset_past_the_end" ? t("Passa do fim do stream") : plan.error.message);
	const nothing = plan.data && !plan.data.again && !plan.data.skips;
	return (
		<Dialog
			title={t("Voltar {stream} no tempo", { stream: stream.stream })}
			onClose={onClose}
			onSubmit={() => plan.data && !nothing && send()}
			actions={
				<>
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button submit variant="primary" icon="undo" disabled={!plan.data || nothing || plan.isFetching || move.isPending}>
						{t("Mudar")}
					</Button>
				</>
			}
		>
			<div className="qu-move">
				{groups.length > 1 && <Select label={t("Quem lê")} value={group} options={groups.map((one) => ({ value: one.group, text: one.group }))} onChange={setGroup} />}
				<Select label={t("Ler")} value={where} options={WHERE} onChange={(value) => setWhere(value as Where)} />
				{where === "time" && <Input label={t("Momento")} type="datetime-local" value={time} onChange={setTime} />}
				{where === "offset" && parts.length > 1 && (
					<Select label={t("Partição")} value={String(partition)} options={parts.map((part) => ({ value: String(part.partition), text: String(part.partition) }))} onChange={(value) => setChosen(Number(value))} />
				)}
				{where === "offset" && <Input label={t("Número")} value={offset} onChange={setOffset} error={to ? undefined : t("Use um número")} />}
				{error && (
					<p role="alert" className="err">
						{error}
					</p>
				)}
			</div>
			<div className="qu-plan">
				<KeyValue label={t("Rodam de novo")}>
					<Mono color={plan.data?.again ? "t1" : "t3"}>{plan.data ? count(plan.data.again) : "…"}</Mono>
				</KeyValue>
				<KeyValue label={t("Ficam sem rodar")}>
					<Mono color={plan.data?.skips ? "rtxt" : "t3"}>{plan.data ? count(plan.data.skips) : "…"}</Mono>
				</KeyValue>
			</div>
		</Dialog>
	);
}
