import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useState } from "react";
import { ApiError } from "@/api/client";
import { useCan } from "@/api/hooks";
import { nodeQueries, useNodeTests } from "@/api/nodes";
import { type Source, planQueries, useWrite } from "@/api/plans";
import type { NodeContract, NodeDetail, Schema } from "@/api/types";
import { Button, Dialog, Editor, Input, Mark, Mono, Panel, Select, Skeleton, Status, Tabs } from "@/ds";
import { brief } from "@/lib/format";
import { t } from "@/lib/lang";
import { Leave } from "@/shell/Leave";
import { Header, Page, Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { nodeName } from "./names";
import { type Case, type TestFile, portsText, pretty, readErrors, readJson, readPorts, sample } from "./write";

export function EditNodePage({ id }: { id: string }) {
	const can = useCan();
	const node = useQuery(nodeQueries.node(id));
	const { file, handler, tests } = node.data?.facts ?? {};
	const contract = useQuery(planQueries.source(file));
	const code = useQuery(planQueries.source(handler));
	const test = useQuery(planQueries.source(tests?.file ?? file?.replace(".contract.json", ".test.json")));
	const error = node.error ?? contract.error ?? code.error ?? test.error;
	const ready = node.data && contract.data && code.data && test.data !== undefined;
	return (
		<Page label={t("Escrever o bloco")}>
			<div style={{ display: "contents" }}>
				{ready && can.build ? (
					<Workbench node={node.data} contract={contract.data as Source} code={code.data as Source} test={test.data ?? { file: (file ?? "").replace(".contract.json", ".test.json"), hash: "", text: "" }} />
				) : (
					<>
						<Header path={[{ text: t("Blocos"), link: { to: "/blocks" } }]} title={node.data ? nodeName(node.data) : id} />
						<div className="page-body scr">
							{error && !ready ? (
								<Trouble error={error} retry={() => [node, contract, code, test].forEach((one) => one.refetch())} shape="b" />
							) : ready ? (
								<Trouble error={new ApiError(403, "read_only", "")} retry={() => {}} />
							) : (
								<div className="write" aria-busy="true">
									<div className="write-form gp" style={{ height: 380, borderRadius: 20 }} />
									<div className="write-code">
										<Panel title={<Skeleton width={120} />}>
											<div style={{ height: 260 }} />
										</Panel>
									</div>
								</div>
							)}
						</div>
					</>
				)}
			</div>
		</Page>
	);
}

type Part = "code" | "contract" | "test";

function Workbench({ node, contract, code, test }: { node: NodeDetail; contract: Source; code: Source; test: Source }) {
	const go = useNavigate();
	const say = useSay();
	const write = useWrite();
	const runs = useNodeTests(node.id);
	const files = { contract, code, test };
	// What was open when the writing began: a save says so, and the app refuses it when somebody else wrote since.
	const [base, setBase] = useState(files);
	const [text, setText] = useState({ contract: contract.text, code: code.text, test: test.text });
	const [at, setAt] = useState<Part>("code");
	const [adding, setAdding] = useState(false);
	const [testing, setTesting] = useState(false);
	const parts: Part[] = ["code", "contract", "test"];
	const changed = parts.filter((part) => text[part] !== base[part].text);
	const dirty = changed.length > 0;

	// Another window or an editor wrote the file: it is shown when nothing here would be lost.
	useEffect(() => {
		if (dirty || write.isPending) return;
		setBase({ contract, code, test });
		setText({ contract: contract.text, code: code.text, test: test.text });
	}, [contract, code, test, dirty, write.isPending]);

	const known = readJson<NodeContract>(text.contract);
	const suite = readJson<TestFile>(text.test || pretty({ node: node.id, cases: [] }));
	const broken = !known ? t("O contrato não é JSON") : !suite ? t("O teste não é JSON") : undefined;
	const set = (part: Part, next: string) => setText((now) => ({ ...now, [part]: next }));
	const edit = (more: Partial<NodeContract>) => known && set("contract", pretty({ ...known, ...more }, text.contract));

	const save = (after?: () => void) => {
		if (broken) {
			say({ text: broken, color: "red" });
			return;
		}
		if (!dirty) {
			after?.();
			return;
		}
		const saved = { ...text };
		write.mutate(
			{ files: Object.fromEntries(changed.map((part) => [base[part].file, { text: text[part], base: base[part].hash || undefined }])) },
			{
				onSuccess: () => {
					setBase((now) => Object.fromEntries(parts.map((part) => [part, { ...now[part], text: saved[part] }])) as typeof files);
					after?.();
				},
				onError: (error) => {
					setTesting(false);
					say({ text: error instanceof ApiError && error.code === "changed" ? t("Alguém mudou este arquivo. Abra de novo") : error.message, color: "red" });
				},
			},
		);
	};
	const run = () => {
		setTesting(true);
		// The app loads what was written a moment later.
		save(() => setTimeout(() => runs.start(["cases"]), dirty ? 600 : 0));
	};
	useEffect(() => {
		if (runs.running || runs.ended.cases || runs.error) setTesting(false);
	}, [runs.running, runs.ended.cases, runs.error]);

	const events = (runs.running ? runs.run : runs.ended.cases)?.events ?? [];
	const results = new Map(events.flatMap((event) => (event.case ? [[event.case.name, event.case] as const] : [])));
	const stopped = runs.ended.cases?.state === "error" ? (runs.ended.cases.events?.at(-1)?.message ?? t("Os testes não rodaram")) : runs.error?.message;
	const busy = testing || !!runs.running;
	const name = (part: Part) => base[part].file.split("/").pop() ?? "";

	return (
		<>
			<Header
				path={[
					{ text: t("Blocos"), link: { to: "/blocks" } },
				]}
				title={nodeName(node)}
				keep
				right={
					<>
						<Button onClick={() => go({ to: "/blocks/node/$", params: { _splat: node.id } })}>{t("Ver ficha")}</Button>
						<Button variant="secondary" icon="check" disabled={!dirty || write.isPending} onClick={() => save(() => say({ text: t("Salvo") }))}>
							{t("Salvar")}
						</Button>
					</>
				}
			/>
			<div className="page-body scr">
				<div className="write">
					<div className="write-form">
						<Panel title={t("Bloco")}>
							{known ? (
								<div className="write-in">
									<Mono color="t3">{node.id}</Mono>
									<Ports label={t("Entra")} schema={known.input} onChange={(input) => edit({ input })} />
									<Ports label={t("Sai")} schema={known.output} onChange={(output) => edit({ output })} />
									<Errors value={known.errors ?? []} onChange={(errors) => edit({ errors, retryable: known.retryable?.filter((one) => errors.includes(one)) })} />
								</div>
							) : (
								<div className="write-in">
									<p className="err">
										<Mark color="red" />{t("O contrato não é JSON")}
									</p>
								</div>
							)}
						</Panel>
					</div>
					<div className="write-code">
						<Panel
							title={<Tabs compact label={t("Arquivo")} value={at} onChange={setAt} items={[{ value: "code", text: name("code") }, { value: "contract", text: t("contrato") }, { value: "test", text: t("testes") }]} />}
							right={
								<Button variant="primary" compact icon="play" disabled={busy || write.isPending} onClick={run}>
									{busy ? t("Testando") : t("Testar")}
								</Button>
							}
						>
							<Editor key={at} label={name(at)} value={text[at]} onChange={(next) => set(at, next)} onSave={() => save(() => say({ text: t("Salvo") }))} />
						</Panel>
						<Panel title={t("Testes")} right={<Button compact icon="plus" label={t("Novo teste")} disabled={!suite || !known} onClick={() => setAdding(true)} />}>
							{stopped && (
								<div className="write-in">
									<p className="err" role="alert">
										<Mark color="red" />
										{stopped}
									</p>
								</div>
							)}
							{suite?.cases.map((one, index) => {
								const result = results.get(one.name);
								return (
									// biome-ignore lint/suspicious/noArrayIndexKey: two cases may have one name
									<div key={index} className="tr case">
										<span className="cut" title={brief(one.input)}>
											{one.name}
										</span>
										<span className="cut" title={result?.message}>
											{result ? (
												<Status look={result.ok ? "ok" : "fail"}>
													<span className="cut">{result.ok ? wanted(one) : (result.message?.split("\n")[0] ?? t("falhou"))}</span>
												</Status>
											) : (
												<Mono color="t3">{wanted(one)}</Mono>
											)}
										</span>
										<Button compact icon="trash" label={t("Tirar {name}", { name: one.name })} onClick={() => set("test", pretty({ ...suite, cases: suite.cases.filter((_, other) => other !== index) }, text.test))} />
									</div>
								);
							})}
							{suite && !suite.cases.length && <div className="write-in" style={{ color: "var(--t3)" }}>{t("Nenhum teste")}</div>}
						</Panel>
					</div>
				</div>
			</div>
			<Leave dirty={dirty} />
			{adding && known && suite && (
				<NewCase
					contract={known}
					taken={suite.cases.map((one) => one.name)}
					onClose={() => setAdding(false)}
					onAdd={(one) => {
						set("test", pretty({ ...suite, cases: [...suite.cases, one] }, text.test));
						setAdding(false);
					}}
				/>
			)}
		</>
	);
}

const wanted = ({ expect }: Case) => expect.error ?? (expect.output && Object.keys(expect.output).length ? brief(expect.output) : t("responde"));

/** The fields of one side, as lines. What cannot be read yet stays in the box and leaves the contract as it was. */
function Ports({ label, schema, onChange }: { label: string; schema: Schema | undefined; onChange: (schema: Schema) => void }) {
	const outside = useMemo(() => portsText(schema), [schema]);
	const [text, setText] = useState(outside);
	const [error, setError] = useState<string>();
	useEffect(() => {
		setText((now) => {
			const read = readPorts(now, schema);
			return "schema" in read && portsText(read.schema) === outside ? now : outside;
		});
		setError(undefined);
	}, [outside, schema]);
	return (
		<Input
			label={label}
			value={text}
			multiline
			rows={Math.max(2, text.split("\n").length)}
			placeholder={t("cliente: texto")}
			error={error}
			onChange={(next) => {
				setText(next);
				const read = readPorts(next, schema);
				setError("error" in read ? read.error : undefined);
				if ("schema" in read && portsText(read.schema) !== outside) onChange(read.schema);
			}}
		/>
	);
}

function Errors({ value, onChange }: { value: string[]; onChange: (errors: string[]) => void }) {
	const [text, setText] = useState(value.join(", "));
	useEffect(() => setText((now) => (readErrors(now).join() === value.join() ? now : value.join(", "))), [value]);
	return (
		<Input
			label={t("Erros")}
			value={text}
			placeholder={t("sem_cliente")}
			onChange={(next) => {
				setText(next);
				onChange(readErrors(next));
			}}
		/>
	);
}

function NewCase({ contract, taken, onClose, onAdd }: { contract: NodeContract; taken: string[]; onClose: () => void; onAdd: (one: Case) => void }) {
	const [name, setName] = useState("");
	const [input, setInput] = useState(() => JSON.stringify(sample(contract.input), null, 2));
	const [ends, setEnds] = useState("");
	const [output, setOutput] = useState(() => JSON.stringify(sample(contract.output), null, 2));
	const [tried, setTried] = useState(false);
	const into = readJson<unknown>(input);
	const out = readJson<unknown>(output);
	const wrongName = !name.trim() ? t("Dê um nome") : taken.includes(name.trim()) ? t("Já existe") : undefined;
	const errors = contract.errors ?? [];
	return (
		<Dialog
			title={t("Novo teste")}
			onClose={onClose}
			onSubmit={() => {
				setTried(true);
				if (wrongName || into === undefined || (!ends && out === undefined)) return;
				onAdd({ name: name.trim(), input: into, expect: ends ? { error: ends } : { output: out } });
			}}
			actions={
				<>
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button variant="primary" submit>
						{t("Criar")}
					</Button>
				</>
			}
		>
			<div className="plan">
				<Input label={t("Nome")} value={name} onChange={setName} mono={false} autoFocus error={tried ? wrongName : undefined} />
				<Input label={t("Entra")} value={input} onChange={setInput} multiline rows={5} error={tried && into === undefined ? t("Não é JSON") : undefined} />
				{errors.length > 0 && <Select label={t("Termina com")} value={ends} options={[{ value: "", text: t("uma resposta") }, ...errors.map((one) => ({ value: one, text: one }))]} onChange={setEnds} />}
				{!ends && <Input label={t("Sai")} value={output} onChange={setOutput} multiline rows={5} error={tried && out === undefined ? t("Não é JSON") : undefined} />}
			</div>
		</Dialog>
	);
}
