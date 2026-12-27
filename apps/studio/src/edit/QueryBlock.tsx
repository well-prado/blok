import { useQuery, useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useEffect, useMemo, useState } from "react";
import { queries as known } from "@/api/hooks";
import { planQueries } from "@/api/plans";
import type { Definition, RunStep, WorkflowInfo } from "@/api/types";
import { shapeOf } from "@/canvas/silhouette";
import { Button, Divider, Editor, Empty, Icon, Input, Mark, MenuItem, Mono, type Place, Popover, Search, Silhouette, Skeleton, below } from "@/ds";
import { plain } from "@/find/rows";
import { count, duration } from "@/lib/format";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { tableQueries } from "@/tables/api";
import { rowsText } from "@/tables/words";
import { DataInput } from "./DataInput";
import { type QueryEdits, type QueryInfo, type QueryProblem, edits } from "./api";
import { type Written, entryAt, entryOf, write } from "./change";
import { type FormProps, StepMore, label } from "./forms";
import { elsewhere, freeQuery, goodName, linesOfWords, mended, paramsFor, paramsOf, queryOf, starter, withQuery, writes } from "./sql";

export const QUERY_BLOCK = { w: 800, h: 470, whole: true };

interface Props extends Omit<FormProps, "onChange"> {
	/** The workflow being changed. */
	workflow: string;
	/** The queries written here and not saved. */
	written: QueryEdits;
	onChange: (next: Definition, joined?: string, queries?: QueryEdits) => void;
	/** What the block did in the run that shows. */
	step?: RunStep;
	/** That run was of what is written now, and not of what the app has. */
	tried: boolean;
}

const pick = (values: Written, names: string[]): Written => Object.fromEntries(names.filter((name) => values[name] !== undefined).map((name) => [name, values[name]]));
const without = (all: QueryEdits, name: string): QueryEdits => Object.fromEntries(Object.entries(all).filter(([one]) => one !== name));

/** A block that reads or writes the database: its query, written and tried where it is. */
export function QueryBlock(p: Props) {
	const at = entryOf(p.at);
	const entry = entryAt(p.definition, at);
	const name = queryOf(entry) ?? "";
	const inputs = (entry.inputs ?? {}) as Written;
	const params = (inputs.params ?? {}) as Written;
	const [making, setMaking] = useState<string | null>(null);
	const list = useQuery(edits.queries()).data;
	const mine = p.written[name];
	const file = useQuery({ ...planQueries.source(`queries/${name}.sql`), enabled: !!name && !(mine && mine.base === null) });
	const text = mine?.text ?? file.data?.text;
	const names = useMemo(() => paramsOf(text ?? ""), [text]);
	const taken = (one: string) => one in p.written || !!list?.some((query) => query.name === one);
	const problem = useProblem(elsewhere(entry) ? undefined : mine?.text);

	const type = (next: string) => {
		const back = file.data && next === file.data.text;
		const queries = back ? without(p.written, name) : { ...p.written, [name]: { text: next, base: mine ? mine.base : (file.data?.hash ?? null) } };
		p.onChange(withQuery(p.definition, at, name, paramsFor(params, names, paramsOf(next))), `query ${name}`, queries);
	};
	const choose = (one: QueryInfo | string) => {
		const [chosen, takes] = typeof one === "string" ? [one, paramsOf(p.written[one]?.text ?? "")] : [one.name, one.params];
		setMaking(null);
		p.onChange(withQuery(p.definition, at, chosen, pick(params, takes)));
	};
	const make = (made: string, sql: string) => {
		setMaking(null);
		p.onChange(withQuery(p.definition, at, made, pick(params, paramsOf(sql))), undefined, { ...p.written, [made]: { text: sql, base: null } });
	};
	const start = () => setMaking(freeQuery([split(p.workflow).folders[0], String(entry.name ?? t("consulta"))].filter(Boolean).join("/"), taken));
	const others = (list?.find((one) => one.name === name)?.usedBy ?? []).filter((id) => id !== p.workflow);
	const copyOf = () => {
		const made = freeQuery(name, taken);
		p.onChange(withQuery(p.definition, at, made, params), undefined, { ...without(p.written, name), [made]: { text: text ?? "", base: null } });
	};

	let main: ReactNode;
	if (making !== null) {
		const wrong = !goodName(making) || taken(making);
		main = <TablePick write={writes(entry)} here={!elsewhere(entry)} off={wrong} onText={(sql) => make(making, sql)} />;
	} else if (!name) {
		main = (
			<div className="well" style={{ flex: 1, display: "grid", placeItems: "center", color: "var(--t3)" }}>
				<Icon name="db" size={40} />
			</div>
		);
	} else if (text === undefined) {
		main = file.isPending ? (
			<Skeleton width="100%" height={150} radius={11} />
		) : (
			<div className="well" style={{ flex: 1, display: "grid", placeItems: "center" }}>
				<Empty shape="hb" scale={0.9} title={file.isError ? t("A consulta não abriu") : t("{name} não existe", { name })} action={file.isError ? <Button variant="secondary" compact icon="refresh" onClick={() => file.refetch()}>{t("Tentar de novo")}</Button> : <Button variant="secondary" compact icon="edit" onClick={() => make(name, "")}>{t("Escrever")}</Button>} />
			</div>
		);
	} else {
		main = (
			<>
				<Sql name={name} text={text} problem={problem} onChange={type} />
				{problem && <Wrong problem={problem} text={text} onFix={type} />}
				{mine && mine.base !== null && others.length > 0 && <UsedBy others={others} onCopy={copyOf} />}
				{!problem && (p.tried || !mine) && p.step && <Brought step={p.step} />}
			</>
		);
	}
	return (
		<div className="open-two">
			<div className="main">{main}</div>
			<div className="form">
				<div className="form-list scr" data-scroll>
					{making !== null ? (
						<Input label={t("Nome")} value={making} onChange={setMaking} error={taken(making) ? t("Já existe") : goodName(making) ? undefined : t("Só letras, números, - e /")} />
					) : (
						<>
							<QuerySelect name={name} list={list ?? []} written={p.written} onChoose={choose} onNew={start} />
							{names.map((param) => (
								<DataInput
									key={param}
									label={label(param)}
									value={params[param]}
									groups={p.groups}
									onChange={(next) => p.onChange(withQuery(p.definition, at, name, { ...params, [param]: next ?? "" }), `${at} params.${param}`)}
								/>
							))}
							{writes(entry) && name && (
								<Input
									label={t("Linhas que mudam")}
									value={inputs.expect === undefined ? "" : String(inputs.expect)}
									placeholder={t("qualquer")}
									onChange={(rows) => /^\d*$/.test(rows) && p.onChange(write(p.definition, at, ["inputs", "expect"], rows === "" ? undefined : Number(rows)), `${at} expect`)}
								/>
							)}
							{name && <StepMore {...p} named />}
						</>
					)}
				</div>
				{making !== null ? (
					<Button onClick={() => setMaking(null)}>{t("Cancelar")}</Button>
				) : (
					p.onTry && (
						<Button variant="secondary" icon="play" disabled={p.trying || !name || !!problem} onClick={p.onTry}>
							{p.trying ? t("Testando") : t("Testar")}
						</Button>
					)
				)}
			</div>
		</div>
	);
}

/** What the database says of the text, a moment after it was typed. */
function useProblem(text: string | undefined): QueryProblem | null {
	const [asked, setAsked] = useState(text);
	useEffect(() => {
		const due = setTimeout(() => setAsked(text), 350);
		return () => clearTimeout(due);
	}, [text]);
	const said = useQuery({ ...edits.sql(asked ?? ""), enabled: !!asked?.trim() });
	return (text && asked === text && said.data) || null;
}

function Sql({ name, text, problem, onChange }: { name: string; text: string; problem: QueryProblem | null; onChange: (text: string) => void }) {
	const paint = useMemo(
		() =>
			linesOfWords(text).map((line) =>
				line.map((word, index) => (
					// biome-ignore lint/suspicious/noArrayIndexKey: a word is its place
					<span key={index} className={word.as}>
						{word.text}
					</span>
				)),
			),
		[text],
	);
	const lines = Math.min(10, Math.max(6, paint.length));
	return (
		<Editor label={t("Consulta {name}", { name })} value={text} onChange={onChange} paint={paint} error={problem?.line ? [problem.line] : []} minLines={6} height={lines * 22 + 20} look="well sql" />
	);
}

/** In our words where they are ours to say, else in the database's. */
export function wrongText(problem: QueryProblem): string {
	const { kind, name, table } = problem;
	if (kind === "column" && name) return table ? t("A tabela {table} não tem {name}", { table, name }) : t("Nenhuma tabela aqui tem {name}", { name });
	if (kind === "table" && name) return t("Não existe a tabela {name}", { name });
	if (kind === "syntax") return name ? t("Não se entende perto de {name}", { name }) : t("A consulta não terminou");
	if (kind === "dollar") return t("Um valor se escreve :nome, e não $1");
	return problem.message;
}

function Wrong({ problem, text, onFix }: { problem: QueryProblem; text: string; onFix: (text: string) => void }) {
	const { name, suggestion } = problem;
	return (
		<div className="said" role="alert">
			<Mark color="red" />
			<span className="grow" title={problem.message}>
				{wrongText(problem)}
			</span>
			{name && suggestion && (
				<Button variant="secondary" compact onClick={() => onFix(mended(text, problem.line ?? null, name, suggestion))}>
					{t("Usar {name}", { name: suggestion })}
				</Button>
			)}
		</div>
	);
}

function UsedBy({ others, onCopy }: { others: string[]; onCopy: () => void }) {
	const workflows = useQuery(known.workflows()).data;
	const drawn = others.map((id) => workflows?.find((one) => one.id === id)).filter((one): one is WorkflowInfo => !!one);
	return (
		<div className="said-box">
			<div className="said">
				<Mark color="amber" />
				<span className="grow">{others.length === 1 ? t("Muda também em 1 workflow") : t("Muda também em {count} workflows", { count: others.length })}</span>
				<Button variant="secondary" compact icon="copy" onClick={onCopy}>
					{t("Fazer uma cópia")}
				</Button>
			</div>
			<div style={{ display: "flex", gap: "12px 22px", flexWrap: "wrap", paddingLeft: 19 }}>
				{drawn.slice(0, 4).map((one) => (
					<span key={one.id} style={{ display: "flex", alignItems: "center", gap: 10, fontSize: 13 }}>
						<Silhouette shape={shapeOf(one, undefined)} scale={0.6} />
						{split(one.id).name}
					</span>
				))}
				{others.length > 4 && <Mono color="t3">{t("mais {rest}", { rest: others.length - 4 })}</Mono>}
			</div>
		</div>
	);
}

const MOST_ROWS = 50;
const cell = (value: unknown) => (value === null || value === undefined ? "" : typeof value === "object" ? JSON.stringify(value) : String(value));

/** What it brought, as a table. */
function Brought({ step }: { step: RunStep }) {
	const output = step.output.kept ? (step.output.value as { rows?: unknown; rowsAffected?: number } | null) : null;
	if (step.state === "failed") {
		return (
			<div className="said" role="alert">
				<Mark color="red" />
				<span className="grow">{step.message ?? step.error ?? t("Falhou")}</span>
			</div>
		);
	}
	if (!output || !Array.isArray(output.rows)) return null;
	const rows = output.rows.filter((row): row is Written => typeof row === "object" && row !== null);
	const columns = Object.keys(rows[0] ?? {});
	const many = rows.length || !output.rowsAffected ? rows.length : output.rowsAffected;
	const said = `${count(many)} ${many === 1 ? t("linha|table") : t("linhas|table")}${step.durationMs === undefined ? "" : `, ${duration(step.durationMs)}`}`;
	return (
		<div style={{ display: "flex", flexDirection: "column", minHeight: 0 }}>
			<div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", minHeight: 28 }}>
				<Mono color="t3" size={12.5}>
					{t("Resultado")}
				</Mono>
				<Mono color="t3" size={12.5}>
					{said}
				</Mono>
			</div>
			{columns.length > 0 && (
				<div className="brought m scr sel" data-scroll>
					<table>
						<thead>
							<tr>
								{columns.map((column) => (
									<th key={column}>{column}</th>
								))}
							</tr>
						</thead>
						<tbody>
							{rows.slice(0, MOST_ROWS).map((row, index) => (
								// biome-ignore lint/suspicious/noArrayIndexKey: a row is its place
								<tr key={index}>
									{columns.map((column) => (
										<td key={column} title={cell(row[column])}>
											{cell(row[column])}
										</td>
									))}
								</tr>
							))}
						</tbody>
					</table>
				</div>
			)}
		</div>
	);
}

function QuerySelect(p: { name: string; list: QueryInfo[]; written: QueryEdits; onChoose: (query: QueryInfo | string) => void; onNew: () => void }) {
	const [at, setAt] = useState<Place | null>(null);
	const [words, setWords] = useState("");
	const close = () => {
		setAt(null);
		setWords("");
	};
	const has = (one: QueryInfo) => plain(`${one.name} ${one.reads.join(" ")} ${one.writes.join(" ")}`).includes(plain(words));
	const fresh = Object.entries(p.written).filter(([name, one]) => one.base === null && plain(name).includes(plain(words)));
	const found = p.list.filter(has);
	return (
		<div className="lab">
			<span>{t("Consulta")}</span>
			<button type="button" className="in" aria-haspopup="menu" aria-expanded={!!at} aria-label={t("Consulta: {name}", { name: p.name || t("escolher") })} onClick={(event) => setAt(below(event.currentTarget, 330, "right"))} style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
				<span className={p.name ? "m cut" : "cut"} style={p.name ? { fontSize: 13 } : { color: "var(--t3)" }} title={p.name}>
					{p.name || t("Escolher")}
				</span>
				<span style={{ color: "var(--t3)", display: "flex" }}>
					<Icon name="down" />
				</span>
			</button>
			{at && (
				<Popover label={t("Consulta")} at={at} width={330} onClose={close}>
					<div style={{ paddingBottom: 6 }}>
						<Search value={words} onChange={setWords} placeholder={t("Buscar consulta")} width="100%" autoFocus />
					</div>
					<MenuItem
						icon="plus"
						onClick={() => {
							close();
							p.onNew();
						}}
					>
						{t("Escrever uma consulta")}
					</MenuItem>
					{(fresh.length > 0 || found.length > 0) && <Divider />}
					{fresh.map(([name]) => (
						<Row key={name} name={name} sub={t("nova")} on={name === p.name} onClick={() => { close(); p.onChoose(name); }} />
					))}
					{found.slice(0, 60).map((one) => (
						<Row key={one.name} name={one.name} sub={one.writes[0] ?? one.reads[0] ?? ""} on={one.name === p.name} onClick={() => { close(); p.onChoose(one); }} />
					))}
				</Popover>
			)}
		</div>
	);
}

const Row = ({ name, sub, on, onClick }: { name: string; sub: string; on: boolean; onClick: () => void }) => (
	<MenuItem icon="db" selected={on} onClick={onClick} right={<Mono color="t3" size={12}>{sub}</Mono>}>
		<span className="m cut" style={{ display: "block", fontSize: 13 }} title={name}>
			{name}
		</span>
	</MenuItem>
);

/** A new query starts from a table, or from nothing. */
function TablePick({ write: writing, here, off, onText }: { write: boolean; here: boolean; off: boolean; onText: (sql: string) => void }) {
	const cache = useQueryClient();
	const list = useQuery({ ...tableQueries.list(), enabled: here, retry: false });
	const [words, setWords] = useState("");
	const [busy, setBusy] = useState(false);
	const found = (list.data ?? []).filter((table) => plain(table.name).includes(plain(words)));
	const choose = async (table: string) => {
		setBusy(true);
		const { columns } = await cache.fetchQuery(tableQueries.one(table)).catch(() => ({ columns: [] }));
		onText(starter(table, columns, writing));
	};
	return (
		<>
			{here && !list.isError && (
				<>
					<div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 12 }}>
						<span style={{ fontSize: 15, lineHeight: "20px", fontWeight: 500 }}>{writing ? t("Gravar em qual tabela?") : t("Ler qual tabela?")}</span>
						<Search value={words} onChange={setWords} placeholder={t("Buscar tabela")} width={200} />
					</div>
					<div className="tables-pick scr" data-scroll>
						{list.isPending && [0, 1, 2, 3].map((index) => <Skeleton key={index} width="100%" height={56} radius={12} />)}
						{found.map((table) => (
							<button key={table.name} type="button" className="bk" disabled={busy || off} onClick={() => choose(table.name)}>
								<Icon name="grid" />
								<span className="cut" style={{ flex: 1 }} title={table.name}>
									{table.name}
								</span>
								<Mono color="t3" size={12}>
									{rowsText(table.rows)}
								</Mono>
							</button>
						))}
						{!list.isPending && !found.length && (
							<div style={{ gridColumn: "1 / -1" }}>
								<Empty shape="hb" scale={0.9} title={words ? t("Nenhuma com esse nome") : t("O app não tem tabelas")} />
							</div>
						)}
					</div>
				</>
			)}
			<div style={{ marginTop: "auto" }}>
				<Button icon="code" disabled={busy || off} onClick={() => onText("")}>
					{t("Começar em branco")}
				</Button>
			</div>
		</>
	);
}
