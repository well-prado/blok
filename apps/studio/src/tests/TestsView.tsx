import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useState } from "react";
import type { ApiError } from "@/api/client";
import type { Definition, RunDetail } from "@/api/types";
import { Button, Code, Empty, Mark, Mono, Panel, Table } from "@/ds";
import { duration } from "@/lib/format";
import { t } from "@/lib/lang";
import { Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { CaseDialog } from "./CaseDialog";
import { type CaseResult, isOf, startTests, stopTests, tests, useTestRun } from "./api";
import { FAULTS, faultLines, plainError, saidOf } from "./faults";

const COLUMNS = [
	{ name: t("Caso"), width: "minmax(0, 1fr)" },
	{ name: t("Resposta"), width: "90px" },
	{ name: t("Tempo"), width: "70px", align: "right" as const },
];
const GRID = [{ name: t("Bloco"), width: "minmax(120px, 1fr)" }, ...FAULTS.map((one) => ({ name: <span className="fault-cell">{one.name}</span>, width: "minmax(72px, 0.8fr)" }))];

/** The tests of a workflow: what each case answers, and what happens when things go wrong half way. */
export function TestsView({ id, definition, last, hasRoute, signsIn }: { id: string; definition?: Definition; last: RunDetail | null; hasRoute: boolean; signsIn: boolean }) {
	const cache = useQueryClient();
	const say = useSay();
	const go = useNavigate();
	const list = useQuery({ ...tests.list(), retry: false });
	const file = list.data?.files.find((one) => one.id === id);
	const written = useQuery({ ...tests.written(file?.file ?? ""), enabled: !!file?.file }).data;
	const runs = list.data?.runs.filter((run) => isOf(run, id)) ?? [];
	const cases = useTestRun(runs.find((run) => run.what.kind === "cases"));
	const faults = useTestRun(runs.find((run) => run.what.kind === "faults"));
	const [chosen, setChosen] = useState<string | null>(null);
	const [adding, setAdding] = useState(false);
	/** After the cases come the faults, one run at a time. */
	const [next, setNext] = useState<string | null>(null);

	const start = useMutation({
		mutationFn: startTests,
		onSuccess: () => cache.invalidateQueries({ queryKey: ["tests"], exact: true }),
		onError: (error: ApiError) => {
			setNext(null);
			say({ text: error.code === "tests_running" ? t("Já tem testes rodando") : error.message, color: "red" });
		},
	});
	const kept = file?.last && !file.last.stale ? file.last : null;
	const results = useMemo(() => {
		const found = new Map<string, CaseResult>();
		for (const event of cases.events) if (event.event === "case" && event.node === id) found.set(event.case.name, event.case);
		return found;
	}, [cases.events, id]);
	const names = file?.cases ?? [];
	const running = runs.find((run) => run.state === "running");
	const { mutate } = start;
	const newest = runs.find((run) => run.what.kind === "cases")?.id;
	useEffect(() => {
		// `next` holds the run of cases there was before: a newer one has to end first.
		if (next === null || newest === next || !cases.ended) return;
		setNext(null);
		const good = names.find((name) => results.get(name)?.ok);
		mutate({ kind: "faults", workflow: id, case: good });
	}, [next, newest, cases.ended, names, results, id, mutate]);

	const outcomes = faults.events.flatMap((event) => (event.event === "fault" ? [event.outcome] : []));
	const lines = faultLines(outcomes);
	const end = faults.events.at(-1);
	const clean = end?.event === "end" && !outcomes.length ? (end.report?.cleanError ?? end.message ?? (end.report?.steps === 0 ? t("Nada aqui muda fora do pedido") : undefined)) : undefined;
	const broken = lines.flatMap((line) => [...line.cells].filter(([, cell]) => cell.problems.length).map(([fault, cell]) => ({ key: `${line.key}/${fault}`, title: `${line.name}, ${FAULTS.find((one) => one.fault === fault)?.name ?? fault}`, said: cell.problems.join("\n") })));

	const failing = names.find((name) => results.get(name)?.ok === false);
	const shown = chosen ?? failing ?? broken[0]?.key ?? null;
	const failed = names.includes(shown ?? "") ? results.get(shown ?? "") : undefined;
	const fault = broken.find((one) => one.key === shown);
	const passed = [...results.values()].filter((one) => one.ok).length;

	if (list.isError) return <Trouble error={list.error} retry={list.refetch} />;
	if (list.isPending) return null;
	const dialog = adding && (
		<CaseDialog
			workflow={id}
			definition={definition}
			last={last}
			signsIn={signsIn}
			taken={names}
			onClose={() => setAdding(false)}
			onDone={(name) => {
				setAdding(false);
				setChosen(name);
				cache.invalidateQueries({ queryKey: ["tests"] });
				mutate({ kind: "cases", only: [id] });
			}}
		/>
	);
	if (!names.length && !outcomes.length && !running && !clean) {
		return (
			<div className="page-mid">
				<Empty
					shape="hbd"
					title={file?.broken ? t("O arquivo de testes não se lê") : hasRoute ? t("Nenhum teste") : t("Só um pedido HTTP tem casos")}
					action={
						<span style={{ display: "flex", gap: 8 }}>
							{hasRoute && !file?.broken && (
								<Button variant="primary" onClick={() => setAdding(true)}>
									{last ? t("Usar o último pedido") : t("Escrever um")}
								</Button>
							)}
							<Button variant="secondary" disabled={start.isPending} onClick={() => mutate({ kind: "faults", workflow: id })}>
								{t("Testar falhas")}
							</Button>
						</span>
					}
				/>
				{dialog}
			</div>
		);
	}
	return (
		<div className="page-body scr">
			<div style={{ display: "flex", alignItems: "center", gap: 8 }}>
				{running ? (
					<Button variant="secondary" icon="x" onClick={() => stopTests(running.id).then(() => cache.invalidateQueries({ queryKey: ["tests"], exact: true }))}>
						{t("Parar")}
					</Button>
				) : (
					<Button
						variant="primary"
						icon="play"
						disabled={start.isPending || next !== null}
						onClick={() => {
							setChosen(null);
							if (!names.length) return mutate({ kind: "faults", workflow: id });
							setNext(newest ?? "");
							mutate({ kind: "cases", only: [id] });
						}}
					>
						{t("Rodar todos")}
					</Button>
				)}
				{hasRoute && (
					<Button variant="secondary" icon="plus" onClick={() => setAdding(true)}>
						{t("Novo teste")}
					</Button>
				)}
				<span style={{ marginLeft: "auto" }}>
					{running ? (
						<Mono color="gtxt">{running.what.kind === "faults" ? t("falhas {count}", { count: outcomes.length }) : t("casos {count}", { count: results.size })}</Mono>
					) : (
						results.size > 0 && <Mono color={passed < results.size ? "rtxt" : "t2"}>{t("{passed} de {size}", { passed, size: results.size })}</Mono>
					)}
				</span>
			</div>
			<div className="tests-two">
				{names.length > 0 && (
					<Panel title={t("Casos")}>
						<Table
							label={t("Casos")}
							columns={COLUMNS}
							rows={names.map((name) => {
								const result = results.get(name);
								// Before the first run here, what the last one found is still true.
								const ok = result ? result.ok : kept && !(running?.what.kind === "cases") ? !kept.failed?.includes(name) : undefined;
								const wants = written?.find((one) => one.name === name)?.expect?.status;
								const got = /got (\d{3})\b/.exec(result?.message ?? "")?.[1];
								return {
									key: name,
									selected: name === shown,
									onPick: () => setChosen(name),
									cells: [
										<span key="name" style={{ display: "flex", alignItems: "center", gap: 10, color: ok === false ? "var(--rtxt)" : undefined }}>
											<Mark color={ok === undefined ? "mb" : ok ? "green" : "red"} live={!result && running?.what.kind === "cases"} />
											<span className="cut" title={name}>
												{name}
											</span>
										</span>,
										<Mono key="status" color={result?.ok === false ? "rtxt" : "t2"}>
											{got ?? wants ?? ""}
										</Mono>,
										<Mono key="ms" color="t3">
											{result ? duration(result.ms) : ""}
										</Mono>,
									],
								};
							})}
						/>
					</Panel>
				)}
				<div style={{ display: "grid", gap: 16, minWidth: 0 }}>
					{(lines.length > 0 || clean) && (
						<Panel title={t("Quando tudo dá errado")}>
							{clean && <p style={{ padding: "0 20px 20px", color: "var(--t2)", fontSize: 14 }}>{plainError(clean)}</p>}
							{lines.length > 0 && (
								<Table
									label={t("Falhas")}
									columns={GRID}
									minWidth={720}
									rows={lines.map((line) => ({
										key: line.key,
										cells: [
											line.name,
											...FAULTS.map(({ fault, name }) => {
												const cell = line.cells.get(fault);
												const bad = !!cell?.problems.length;
												const mark = <Mark color={!cell ? "mb" : bad ? "red" : "green"} size={12} />;
												const text = `${line.name}, ${name}: ${!cell ? t("não se aplica") : bad ? t("quebrou") : t("certo")}`;
												return bad ? (
													<button key={fault} type="button" className="fault-cell" aria-label={text} title={text} onClick={() => setChosen(`${line.key}/${fault}`)}>
														{mark}
													</button>
												) : (
													<span key={fault} role="img" className="fault-cell" aria-label={text} title={text}>
														{mark}
													</span>
												);
											}),
										],
									}))}
								/>
							)}
						</Panel>
					)}
					{(failed || fault) && (failed ? !failed.ok : true) && (
						<Panel
							title={failed?.name ?? fault?.title}
							right={
								failed && (
									<Button compact variant="secondary" onClick={() => go({ to: "/w/$", params: { _splat: id }, search: { case: failed.name } })}>
										{t("Ver no canvas")}
									</Button>
								)
							}
						>
							<div className="sel" style={{ paddingBottom: 12 }}>
								<Code lines={saidOf(failed?.message ?? fault?.said ?? "")} />
							</div>
						</Panel>
					)}
				</div>
			</div>
			{dialog}
		</div>
	);
}

