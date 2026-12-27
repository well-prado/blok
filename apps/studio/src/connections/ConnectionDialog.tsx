import { Link } from "@tanstack/react-router";
import { useState } from "react";
import type { ApiError } from "@/api/client";
import { Button, Dialog, Input, KeyValue, Mono, Status } from "@/ds";
import { count, duration, moment } from "@/lib/format";
import { split } from "@/lib/names";
import { useSay } from "@/shell/Toasts";
import { type Connection, type Connections, type TestAsk, type Tested, useConnect, useDisconnect, useRemove, useTest } from "./api";
import { ConnectionForm } from "./ConnectionForm";
import { askOf, labelOf, stateOf, troubleOf, workflows } from "./words";

/** How many workflows are named before they become a number. */
const NAMED = 3;

function Users({ ids }: { ids: string[] }) {
	if (!ids.length) return <Mono color="t3">ninguém</Mono>;
	if (ids.length > NAMED) return <Mono>{workflows(ids.length)}</Mono>;
	return (
		<span className="cn-users">
			{ids.map((id) => (
				<Link key={id} to="/w/$" params={{ _splat: id }} className="m quiet-link">
					{split(id).name}
				</Link>
			))}
		</span>
	);
}

type Asking = { do: "fields"; at?: string } | { do: "remove" } | { do: "inputs"; ask: string[] } | { do: "cost"; cost: string; inputs?: Record<string, string> };

/** One connection: how it is, what it holds by name, and what can be done with it. */
export function ConnectionDialog({ connection, can, onClose }: { connection: Connection; can: Connections["can"]; onClose: () => void }) {
	const { name, state, refused, budget, usedBy } = connection;
	const account = connection.kind === "account";
	const look = stateOf(state);
	const say = useSay();
	const test = useTest(name);
	const connect = useConnect(name);
	const [asking, setAsking] = useState<Asking | null>(null);
	const [result, setResult] = useState<Tested | null>(null);
	const since = refused?.sinceAtMs ?? (state === "ok" ? null : connection.stateSinceAtMs);
	const stopped = [...new Set(refused?.stopped.map((one) => one.workflow))];
	const lacking = connection.asks.filter((ask) => !ask.given && !ask.optional);

	const run = (ask: TestAsk) => {
		setResult(null);
		test.mutate(ask, {
			onSuccess: (answer) => {
				setAsking(null);
				setResult(answer);
			},
			onError: (error) => {
				const more = askOf(error);
				if (!more) {
					setAsking(null);
					say({ text: troubleOf(error), color: "red" });
				} else setAsking("ask" in more ? { do: "inputs", ask: more.ask } : { do: "cost", cost: more.cost, inputs: ask.inputs });
			},
		});
	};
	const enter = () =>
		connect.mutate(`/__blok/studio/connections?open=${encodeURIComponent(name)}`, {
			onSuccess: ({ url }) => (url ? location.assign(url) : say({ text: `${name} conectada` })),
			onError: (error) => say({ text: troubleOf(error), color: "red" }),
		});

	if (asking?.do === "fields") {
		const done = () => {
			setAsking(null);
			setResult(null);
			say({ text: `${name} guardada` });
		};
		return <ConnectionForm title={name} name={name} asks={connection.asks} at={asking.at} onClose={() => setAsking(null)} onDone={done} />;
	}
	if (asking?.do === "remove") return <Remove connection={connection} onClose={() => setAsking(null)} onDone={onClose} />;
	if (asking?.do === "inputs") return <Inputs name={name} ask={asking.ask} busy={test.isPending} onClose={() => setAsking(null)} onSend={(inputs) => run({ inputs })} />;
	if (asking?.do === "cost") {
		return (
			<Dialog
				title={`Testar ${name}?`}
				onClose={() => setAsking(null)}
				onSubmit={() => run({ inputs: asking.inputs, confirm: true })}
				actions={
					<>
						<Button onClick={() => setAsking(null)}>Cancelar</Button>
						<Button submit variant="primary" disabled={test.isPending}>
							Testar
						</Button>
					</>
				}
			>
				<p>O serviço cobra por esta chamada.</p>
				<p style={{ color: "var(--t2)" }}>{asking.cost}</p>
			</Dialog>
		);
	}

	const empty = state === "missing";
	return (
		<Dialog
			title={name}
			onClose={onClose}
			actions={
				<>
					{!empty && (account ? can.connect && state !== "not_connected" : can.write) && (
						<Button variant="danger" icon={account ? "plug" : "trash"} onClick={() => setAsking({ do: "remove" })}>
							{account ? "Desligar" : "Tirar"}
						</Button>
					)}
					{connection.canTest && state !== "not_connected" && (
						<Button variant="secondary" icon="play" disabled={test.isPending} onClick={() => run({})}>
							{test.isPending ? "Testando" : "Testar"}
						</Button>
					)}
					{account && can.connect && (state !== "ok" || !!connection.missingScopes?.length) && (
						<Button variant="primary" icon="refresh" disabled={connect.isPending} onClick={enter}>
							{state === "not_connected" ? "Entrar" : "Entrar de novo"}
						</Button>
					)}
					{!account && can.write && (empty || state === "refused" || state === "unreadable") && (
						<Button variant="primary" onClick={() => setAsking({ do: "fields" })}>
							{empty ? "Preencher" : "Trocar"}
						</Button>
					)}
				</>
			}
		>
			<div className="cn-rows">
				<KeyValue label="Estado">
					<Status look={look.look}>{look.word}</Status>
				</KeyValue>
				{result && (
					<KeyValue label="Teste">
						{result.error ? <span className="cn-why">{troubleOf(result.error)}</span> : <Status look="ok">Respondeu em {duration(result.tookMs)}</Status>}
					</KeyValue>
				)}
				{since != null && (
					<KeyValue label="Desde">
						<Mono>{moment(since)}</Mono>
					</KeyValue>
				)}
				{stopped.length > 0 && (
					<KeyValue label="Parou">
						<Users ids={stopped} />
					</KeyValue>
				)}
				{connection.error && (
					<KeyValue label="Motivo">
						<span className="cn-why">{connection.error}</span>
					</KeyValue>
				)}
				{connection.account && (
					<KeyValue label="Conta">
						<Mono>{connection.account}</Mono>
					</KeyValue>
				)}
				{account && !connection.renewsItself && connection.expiresAtMs != null && (
					<KeyValue label="Vence">
						<Mono>{moment(connection.expiresAtMs)}</Mono>
					</KeyValue>
				)}
				{!!connection.missingScopes?.length && (
					<KeyValue label="Faltou permitir">
						<Mono color="rtxt">{connection.missingScopes.join(", ")}</Mono>
					</KeyValue>
				)}
				{!account &&
					connection.asks
						.filter((ask) => ask.given || lacking.includes(ask))
						.map((ask) => (
							<KeyValue key={ask.name} label={<span title={ask.about ?? undefined}>{labelOf(ask.name)}</span>}>
								<Mono color={ask.given ? "t2" : "t3"}>{ask.given ? "guardado" : "vazio"}</Mono>
								{can.write && (
									<Button compact variant="secondary" onClick={() => setAsking({ do: "fields", at: ask.name })} label={`${ask.given ? "Trocar" : "Preencher"} ${labelOf(ask.name)}`}>
										{ask.given ? "Trocar" : "Preencher"}
									</Button>
								)}
							</KeyValue>
						))}
				<KeyValue label="Usada por">
					<Users ids={usedBy} />
				</KeyValue>
				{budget && (
					<KeyValue label={budget.perMs === 86_400_000 ? "Hoje" : `Em ${duration(budget.perMs)}`}>
						<Mono color={budget.used >= budget.limit ? "rtxt" : "t2"}>
							{count(budget.used)} de {count(budget.limit)}
						</Mono>
					</KeyValue>
				)}
			</div>
		</Dialog>
	);
}

function Remove({ connection, onClose, onDone }: { connection: Connection; onClose: () => void; onDone: () => void }) {
	const { name, usedBy } = connection;
	const account = connection.kind === "account";
	const remove = useRemove(name);
	const leave = useDisconnect(name);
	const say = useSay();
	const word = account ? "Desligar" : "Tirar";
	const act = () => {
		const told = {
			onSuccess: () => {
				say({ text: account ? `${name} desligada` : `${name} tirada`, color: "port" as const });
				onDone();
			},
			onError: (error: ApiError) => say({ text: troubleOf(error), color: "red" }),
		};
		if (account) leave.mutate(undefined, told);
		else remove.mutate(undefined, told);
	};
	const text = usedBy.length === 0 ? "Nenhum workflow usa esta conexão." : usedBy.length === 1 ? "1 workflow usa esta conexão e vai parar." : `${workflows(usedBy.length)} usam esta conexão e vão parar.`;
	return (
		<Dialog
			title={`${word} ${name}?`}
			onClose={onClose}
			onSubmit={act}
			actions={
				<>
					<Button onClick={onClose}>Cancelar</Button>
					<Button submit variant="danger" icon={account ? "plug" : "trash"} disabled={remove.isPending || leave.isPending}>
						{word}
					</Button>
				</>
			}
		>
			<p style={{ color: "var(--t2)" }}>{text}</p>
		</Dialog>
	);
}

/** What only the person knows, such as the id of a spreadsheet of theirs. */
function Inputs(p: { name: string; ask: string[]; busy: boolean; onClose: () => void; onSend: (inputs: Record<string, string>) => void }) {
	const [values, setValues] = useState<Record<string, string>>({});
	const whole = p.ask.every((one) => values[one]?.trim());
	return (
		<Dialog
			title={`Testar ${p.name}`}
			onClose={p.onClose}
			onSubmit={() => whole && p.onSend(values)}
			actions={
				<>
					<Button onClick={p.onClose}>Cancelar</Button>
					<Button submit variant="primary" disabled={p.busy || !whole}>
						Testar
					</Button>
				</>
			}
		>
			<div className="cn-form">
				{p.ask.map((one, index) => (
					<Input key={one} label={one} value={values[one] ?? ""} onChange={(value) => setValues({ ...values, [one]: value })} autoFocus={index === 0} />
				))}
			</div>
		</Dialog>
	);
}
