import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { observe } from "@/api/observe";
import { useState } from "react";
import { useCan } from "@/api/hooks";
import { Button, Choice } from "@/ds";
import { durationSeconds } from "@/lib/dashboard/timeRange";
import { t } from "@/lib/lang";
import { Header, Page, Trouble } from "@/shell/Page";
import { Board } from "./Board";
import { EditBoard, NewBoard } from "./EditBoard";
import { Overview } from "./Overview";
import { BoardBar, Range } from "./parts";
import { type BoardSearch, RANGES } from "./search";

/** The range a panel's file asks for, as the nearest one of the list. */
function rangeOfFile(from: string | undefined): number {
	const minutes = (durationSeconds(from?.replace("now-", "") ?? "") ?? 0) / 60;
	return Number(RANGES.find((one) => Number(one.value) >= minutes && minutes > 0)?.value ?? 1440);
}

export function BoardsPage({ search }: { search: BoardSearch }) {
	const go = useNavigate();
	const boards = useQuery(observe.boards()).data ?? [];
	const board = useQuery({ ...observe.board(search.board ?? ""), enabled: !!search.board });
	const change = (next: BoardSearch) => go({ to: "/panels", search: next, replace: true });
	const last = search.last ?? (search.board ? rangeOfFile(board.data?.time?.from) : 1440);
	const can = useCan();
	const [adding, setAdding] = useState(false);
	if (search.board && search.edit && can.build) {
		return (
			<Page label={t("Montar painel")}>
				<Header title={t("Painéis")} />
				<div className="page-body scr">
					<EditBoard key={search.board} name={search.board} minutes={last} />
				</div>
			</Page>
		);
	}
	return (
		<Page label={t("Painéis")}>
			<Header title={t("Painéis")} />
			<div className="page-body scr">
				<BoardBar at="/panels">
					{(boards.length > 0 || search.board) && (
						<Choice
							label={t("Painel")}
							value={search.board ?? ""}
							options={[{ value: "", text: t("Visão geral") }, ...boards.map((one) => ({ value: one.name, text: one.title || one.name }))]}
							onChange={(name) => change({ board: name || undefined, last: search.last })}
						/>
					)}
					<Range value={last} onChange={(minutes) => change({ ...search, last: minutes })} />
					{can.build && search.board && board.data && (
						<Button variant="secondary" icon="edit" onClick={() => go({ to: "/panels", search: { board: search.board, edit: true } })}>
							{t("Editar")}
						</Button>
					)}
					{can.build && !search.board && (
						<Button variant="primary" icon="plus" onClick={() => setAdding(true)}>
							{t("Novo painel")}
						</Button>
					)}
				</BoardBar>
				{adding && <NewBoard taken={boards.map((one) => one.name)} onClose={() => setAdding(false)} />}
				{!search.board ? (
					<Overview minutes={last} />
				) : board.isError ? (
					<Trouble error={board.error} retry={board.refetch} />
				) : (
					board.data && <Board key={search.board} board={board.data} minutes={last} pick={search.pick ?? {}} onPick={(pick) => change({ ...search, pick })} />
				)}
			</div>
		</Page>
	);
}
