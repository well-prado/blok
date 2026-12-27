import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useRef, useState } from "react";
import { ApiError } from "@/api/client";
import { type Source, planQueries, useWrite } from "@/api/plans";
import { pretty, readJson } from "@/blocks/write";
import { Button, Dialog, type IconName, Input, Skeleton } from "@/ds";
import type { BlokDashboard, DashboardPanel, PanelType } from "@/lib/dashboard/types";
import { t } from "@/lib/lang";
import { useTakeBack } from "@/plans/undo";
import { Leave } from "@/shell/Leave";
import { Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { fileName, move, nextId, put, read, remove } from "./arrange";
import { Board } from "./Board";
import { TileDialog, freshTile } from "./TileDialog";

const KINDS: { type: PanelType; text: string; icon: IconName }[] = [
	{ type: "timeseries", text: t("Linha"), icon: "stream" },
	{ type: "bar", text: t("Barras"), icon: "sheet" },
	{ type: "stat", text: t("Número"), icon: "bolt" },
	{ type: "runs", text: t("Execuções"), icon: "play" },
	{ type: "logs", text: "Logs", icon: "code" },
];

const fileOf = (name: string) => `dashboards/${name}.json`;
const wrongText = (error: Error) => (error instanceof ApiError && error.code === "changed" ? t("Alguém mudou este painel. Abra de novo") : error.message);

export function EditBoard({ name, minutes }: { name: string; minutes: number }) {
	const source = useQuery(planQueries.source(fileOf(name)));
	// The file as it was opened: it goes on being what is edited when it is written, or gone, meanwhile.
	const opened = useRef<Source>(null);
	opened.current ??= source.data ?? null;
	const file = opened.current;
	if (!file && (source.isError || source.data === null)) return <Trouble error={source.error ?? new ApiError(404, "not_found", t("Não há {value}", { value: fileOf(name) }))} retry={source.refetch} />;
	if (!file) return <Skeleton width={220} height={24} />;
	const board = readJson<BlokDashboard>(file.text);
	if (!board) return <Trouble error={new ApiError(422, "invalid_file", t("{value} não é JSON", { value: fileOf(name) }))} retry={source.refetch} />;
	return <Editing name={name} minutes={minutes} source={file} board={board} />;
}

function Editing({ name, minutes, source: now, board: first }: { name: string; minutes: number; source: Source; board: BlokDashboard }) {
	const go = useNavigate();
	const say = useSay();
	const write = useWrite();
	const takeBack = useTakeBack();
	const [source] = useState(now);
	const [start] = useState(() => ({ ...first, panels: read(first.panels) }));
	const [board, setBoard] = useState(start);
	const [open, setOpen] = useState<DashboardPanel>();
	const [dropping, setDropping] = useState(false);
	const [pick, setPick] = useState<Record<string, string>>({});
	const done = useRef(false);
	const dirty = board !== start;
	const arrange = (panels: DashboardPanel[]) => setBoard((now) => ({ ...now, panels }));

	const leave = (to?: string) => {
		done.current = true;
		go({ to: "/panels", search: { board: to } });
	};
	// The screen may be gone by the time the app answers.
	const store = (file: { text: string; base: string } | null, done: string, to?: string) =>
		write.mutateAsync({ files: { [source.file]: file } }).then(
			(plan) => {
				say({ text: done, action: takeBack(plan.id) });
				leave(to);
			},
			(error: Error) => say({ text: wrongText(error), color: "red" }),
		);
	const save = () => (dirty ? store({ text: pretty({ ...board, title: board.title.trim() || name }, source.text), base: source.hash }, t("Painel salvo"), name) : leave(name));
	const drop = () => store(null, t("Painel apagado"));

	return (
		<>
			<div className="bar">
				<input className="in board-name" aria-label={t("Nome do painel")} value={board.title} onChange={(event) => setBoard({ ...board, title: event.target.value })} />
				<span style={{ flex: 1 }} />
				<Button icon="trash" label={t("Apagar painel")} onClick={() => setDropping(true)} />
				<Button variant="primary" icon="check" disabled={write.isPending} onClick={save}>
					{t("Pronto")}
				</Button>
			</div>
			<Board
				board={board}
				minutes={minutes}
				pick={pick}
				onPick={setPick}
				tools={(tile, index) => (
					<>
						<Button compact icon="left" label={t("Mover {title} para trás", { title: tile.title })} disabled={index === 0} onClick={() => arrange(move(board.panels, index, -1))} />
						<Button compact icon="right" label={t("Mover {title} para frente", { title: tile.title })} disabled={index === board.panels.length - 1} onClick={() => arrange(move(board.panels, index, 1))} />
						<Button compact icon="edit" label={t("Mudar {title}", { title: tile.title })} onClick={() => setOpen(tile)} />
						<Button compact icon="trash" label={t("Tirar {title}", { title: tile.title })} onClick={() => arrange(remove(board.panels, tile.id))} />
					</>
				)}
			/>
			<section className="board-add" aria-label={t("Colocar no painel")}>
				{KINDS.map(({ type, text, icon }) => (
					<Button key={type} variant="secondary" icon={icon} onClick={() => setOpen(freshTile(type, nextId(board)))}>
						{text}
					</Button>
				))}
			</section>
			{open && (
				<TileDialog
					key={open.id}
					board={board}
					minutes={minutes}
					tile={open}
					onClose={() => setOpen(undefined)}
					onDone={(tile) => {
						arrange(put(board.panels, tile));
						setOpen(undefined);
					}}
				/>
			)}
			{dropping && (
				<Dialog
					title={t("Apagar {title}?", { title: board.title })}
					onClose={() => setDropping(false)}
					actions={
						<>
							<Button onClick={() => setDropping(false)}>{t("Cancelar")}</Button>
							<Button variant="danger" disabled={write.isPending} onClick={drop}>
								{t("Apagar")}
							</Button>
						</>
					}
				/>
			)}
			<Leave dirty={dirty} stays={() => done.current} />
		</>
	);
}

/** Asks a name, writes a panel with nothing in it and opens it to be made. */
export function NewBoard({ taken, onClose }: { taken: string[]; onClose: () => void }) {
	const go = useNavigate();
	const write = useWrite();
	const [title, setTitle] = useState("");
	const name = fileName(title);
	const wrong = taken.includes(name) ? t("Já existe um painel com esse nome") : undefined;
	const ready = !!name && !wrong && !write.isPending;
	const create = () => {
		if (!ready) return;
		const board: BlokDashboard = { $schema: "../.blok/dashboard.schema.json", title: title.trim(), time: { from: "now-24h", to: "now" }, panels: [] };
		write.mutate({ files: { [fileOf(name)]: { text: pretty(board) } } }, { onSuccess: () => {
				onClose();
				go({ to: "/panels", search: { board: name, edit: true } });
			} });
	};
	return (
		<Dialog
			title={t("Novo painel")}
			onClose={onClose}
			onSubmit={create}
			actions={
				<>
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button variant="primary" submit disabled={!ready}>
						{t("Criar")}
					</Button>
				</>
			}
		>
			<Input label={t("Nome")} mono={false} value={title} onChange={setTitle} error={wrong ?? write.error?.message} />
		</Dialog>
	);
}
