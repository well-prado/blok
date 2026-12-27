import { useQueries, useQuery } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { type ReactNode, useMemo } from "react";
import { queries, useCan } from "@/api/hooks";
import { useKnown } from "@/api/known";
import { type TestKind, nodeQueries, useNodeTests } from "@/api/nodes";
import type { Checked, EntryView, NodeDetail } from "@/api/types";
import { iconFor } from "@/canvas/graph";
import { shapeOf } from "@/canvas/silhouette";
import { Button, KeyValue, Mark, Mono, Panel, Silhouette, Skeleton, Status, Tile } from "@/ds";
import { count, duration } from "@/lib/format";
import { split } from "@/lib/names";
import { Header, Page, Trouble } from "@/shell/Page";
import { Command } from "@/shell/copy";
import { BringNode } from "@/plans/Bring";
import { nodeName } from "./names";
import { type Port, connectorName, effectWord, ports } from "./words";

/** How often a durable run tries a step when its contract says nothing. */
const TRIES = 5;

export function NodePage({ id }: { id: string }) {
	const { data: node, error, isPending, refetch } = useQuery(nodeQueries.node(id));
	const can = useCan();
	const go = useNavigate();
	const home = { text: "Blocos", link: { to: "/blocks", search: node ? shelfOf(node) : {} } } as const;
	return (
		<Page label="Bloco">
			<Header path={[home]} title={node ? nodeName(node) : id} keep right={
					node?.add ? (
						can.build ? (
							<BringNode node={node} title={nodeName(node)} />
						) : (
							<Command line={node.add} />
						)
					) : (
						node?.source.kind === "project" &&
						can.build &&
						node.facts?.handler && (
							<Button variant="secondary" icon="edit" onClick={() => go({ to: "/blocks/edit/$", params: { _splat: id } })}>
								Editar
							</Button>
						)
					)
				} />
			<div className="page-body scr">
				{node ? <Sheet node={node} /> : isPending ? <Loading /> : <Trouble error={error} retry={refetch} shape="b" />}
			</div>
		</Page>
	);
}

const shelfOf = ({ source }: NodeDetail) =>
	source.kind === "project" ? {} : source.kind === "builtin" ? ({ from: "builtin" } as const) : { from: "catalog" as const, of: source.name };

function Sheet({ node }: { node: NodeDetail }) {
	const { errors = [], errorMeanings = {}, retryable = [] } = node.contract;
	return (
		<div className="node-page">
			<div className="node-side">
				<Plug node={node} />
			</div>
			<div className="node-main">
				<Facts node={node} />
				{errors.length > 0 && (
					<Panel title="Erros">
						{errors.map((code) => (
							<KeyValue key={code} label={<Mono color="t1">{code}</Mono>}>
								<span className="cut" title={errorMeanings[code]} style={{ color: "var(--t3)" }}>
									{retryable.includes(code) ? "tenta de novo" : "para"}
								</span>
							</KeyValue>
						))}
					</Panel>
				)}
				{node.usedBy.length > 0 && <UsedBy uses={node.usedBy} />}
			</div>
		</div>
	);
}

/** The block itself, open: what goes in by its left side and what comes out by its right. */
function Plug({ node }: { node: NodeDetail }) {
	const into = ports(node.contract.input);
	const out = ports(node.contract.output);
	return (
		<section className="bk plug" aria-label={nodeName(node)}>
			<div className="plug-top">
				<Tile icon={iconFor(node)} size={44} />
				<div style={{ minWidth: 0 }}>
					<h2 className="cut" title={node.description}>
						{nodeName(node)}
					</h2>
					<Mono color="t3">{node.id}</Mono>
				</div>
			</div>
			<Ports name="Entra" side="left" ports={into} />
			<Ports name="Sai" side="right" ports={out} />
		</section>
	);
}

function Ports({ name, side, ports }: { name: string; side: "left" | "right"; ports: Port[] }) {
	return (
		<>
			<h3>{name}</h3>
			{ports.length === 0 && <div className="plug-port" style={{ color: "var(--t3)" }}>nada</div>}
			{ports.map((port) => (
				<div key={port.name} className={`plug-port ${side}`} title={port.about}>
					<Mark color={port.required ? (side === "left" ? "data" : "green") : "port"} size={12} />
					<span className="m cut">{port.name}</span>
					<span className="m cut" style={{ color: "var(--t3)", flex: "none", maxWidth: "50%" }}>
						{port.type}
						{!port.required && ", opcional"}
					</span>
				</div>
			))}
		</>
	);
}

/** Of a check that ran before: whether it passed, or that the block changed since. */
function Last({ last, ok }: { last: Checked | null | undefined; ok: string }) {
	if (!last) return <Status look="off">nunca rodou</Status>;
	if (last.stale) return <Status look="off">mudou desde então</Status>;
	return <Status look={last.ok ? "ok" : "fail"}>{last.ok ? ok : (last.failed?.[0] ?? "falhou")}</Status>;
}

function Facts({ node }: { node: NodeDetail }) {
	const can = useCan();
	const tests = useNodeTests(node.id);
	const { contract, facts, source } = node;
	const { properties = [], proof } = contract;
	const cases = facts?.tests?.cases.length ?? 0;
	const kinds: TestKind[] = [...(facts?.tests?.file ? (["cases"] as const) : []), ...(properties.length ? (["properties"] as const) : []), ...(proof ? (["proofs"] as const) : [])];
	const from = facts?.from ?? (source.kind === "project" ? undefined : source);

	/** What a kind of test says now: its own run on the way, how it ended, or what was known before. */
	const now = (kind: TestKind, before: ReactNode): ReactNode => {
		if (tests.running === kind) {
			const { passed = 0, failed = 0, total } = tests.run ?? {};
			return <Status look="run">{total ? `${passed + failed} de ${total}` : "rodando"}</Status>;
		}
		const run = tests.ended[kind];
		if (!run) return before;
		if (run.state === "error") return <Status look="fail">{run.events?.at(-1)?.message ?? "não rodou"}</Status>;
		return <Status look={run.failed ? "fail" : "ok"}>{run.failed ? `${run.failed} falhou de ${run.passed + run.failed}` : `${run.passed} de ${run.passed}`}</Status>;
	};
	return (
		<Panel
			title="Ficha"
			right={
				can.test &&
				kinds.length > 0 && (
					<Button variant="secondary" compact icon="play" disabled={!!tests.running} onClick={() => tests.start(kinds)}>
						Rodar testes
					</Button>
				)
			}
		>
			{from?.name && (
				<KeyValue label="Vem de">
					<Mono>
						{connectorName(from.name)} {from.version}
					</Mono>
				</KeyValue>
			)}
			{facts && (
				<KeyValue label="Testes">
					{now(
						"cases",
						!cases ? (
							<Status look="off">nenhum</Status>
						) : source.kind === "builtin" ? (
							<Status look="ok">{`${cases} de ${cases}`}</Status>
						) : (
							<Last last={facts.tests?.last} ok={`${cases} de ${cases}`} />
						),
					)}
				</KeyValue>
			)}
			{properties.map((property, index) => (
				<KeyValue key={property.name} label={`Regra: ${property.name}`}>
					{index === 0 && (tests.running === "properties" || tests.ended.properties) ? now("properties", null) : <Mono>{property.holds}</Mono>}
				</KeyValue>
			))}
			{proof && (
				<KeyValue label="Prova">
					{now("proofs", <Last last={facts?.proved} ok={proof.theorems.length === 1 ? "1 teorema" : `${proof.theorems.length} teoremas`} />)}
				</KeyValue>
			)}
			{tests.error && (
				<KeyValue label="Testes">
					<Status look="fail">{tests.error.message}</Status>
				</KeyValue>
			)}
			<KeyValue label="Efeito">
				<Mono>{node.effects.length ? [...new Set(node.effects.map(effectWord))].join(", ") : "nenhum"}</Mono>
			</KeyValue>
			{node.leavesAChange && node.usedBy.length > 0 && <Undo node={node} />}
			{(contract.retryable?.length ?? 0) > 0 && (
				<KeyValue label="Se falhar">
					<Mono>{contract.retries === 0 ? "não tenta de novo" : `até ${count((contract.retries ?? TRIES - 1) + 1)} tentativas`}</Mono>
				</KeyValue>
			)}
			{contract.timeoutMs && (
				<KeyValue label="Tempo máximo">
					<Mono>{duration(contract.timeoutMs)}</Mono>
				</KeyValue>
			)}
			{node.connections.map((connection) => (
				<KeyValue key={connection.handle} label="Conexão">
					{source.kind === "project" || source.kind === "builtin" ? (
						<Status look={connection.connected ? "ok" : connection.optional ? "off" : "fail"}>{connection.connected ? connection.provider : `falta ${connection.provider}`}</Status>
					) : (
						<Mono>{connection.provider}</Mono>
					)}
				</KeyValue>
			))}
			{facts?.handler && (
				<KeyValue label="Código">
					<Mono>{facts.handler}</Mono>
				</KeyValue>
			)}
		</Panel>
	);
}

function undosOf(entries: EntryView[], at: Set<string>): string[] {
	return entries.flatMap((entry) => [
		...(at.has(entry.at) ? (entry.undo ?? []).map((undo) => undo.node ?? undo.kind) : []),
		...undosOf([...(entry.entries ?? []), ...(entry.branches ?? []).flatMap((branch) => branch.entries)], at),
	]);
}

/** What the workflows that call it do to take it back. */
function Undo({ node }: { node: NodeDetail }) {
	const ids = [...new Set(node.usedBy.map((use) => use.workflow))];
	const details = useQueries({ queries: ids.map((id) => ({ ...queries.workflow(id), staleTime: 60_000 })), combine: (all) => all.map((one) => one.data) });
	if (details.some((one) => !one)) return null;
	const undos = new Set(details.flatMap((one) => (one ? undosOf(one.entries, new Set(node.usedBy.filter((use) => use.workflow === one.workflow.id).map((use) => use.at))) : [])));
	return (
		<KeyValue label="Para desfazer">
			<Mono>{undos.size ? [...undos].join(", ") : "nada"}</Mono>
		</KeyValue>
	);
}

function UsedBy({ uses }: { uses: NodeDetail["usedBy"] }) {
	const known = useKnown(useMemo(() => uses.map((use) => use.workflow), [uses]));
	const once = [...new Map(uses.map((use) => [use.workflow, use])).values()];
	return (
		<Panel title="Usado em">
			{once.map((use) => {
				const workflow = known.get(use.workflow);
				return (
					<Link key={use.workflow} to="/w/$" params={{ _splat: use.workflow }} search={{ block: use.at }} className="tr" style={{ gridTemplateColumns: "170px minmax(0, 1fr)" }}>
						<span className="cut" title={use.workflow}>
							{split(use.workflow).name}
						</span>
						<span style={{ display: "flex" }}>{workflow && <Silhouette shape={shapeOf(workflow.info, workflow.entries)} />}</span>
					</Link>
				);
			})}
		</Panel>
	);
}

function Loading() {
	return (
		<div className="node-page" aria-busy="true">
			<div className="node-side">
				<div className="gp" style={{ borderRadius: 20, height: 280 }} />
			</div>
			<div className="node-main">
				<Panel title="Ficha">
					{[90, 130, 70, 110].map((width) => (
						<KeyValue key={width} label={<Skeleton width={width} />}>
							<Skeleton width={width * 0.7} />
						</KeyValue>
					))}
				</Panel>
			</div>
		</div>
	);
}
