import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { type ReactNode, useMemo } from "react";
import { queries, useCan } from "@/api/hooks";
import { type TestKind, nodeQueries, useNodeTests } from "@/api/nodes";
import type { Checked, NodeDetail } from "@/api/types";
import { iconFor } from "@/canvas/graph";
import { shapeOf } from "@/canvas/silhouette";
import { Button, KeyValue, Mark, Mono, Panel, Silhouette, Skeleton, Status, Tile } from "@/ds";
import { count, duration } from "@/lib/format";
import { t } from "@/lib/lang";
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
	const home = { text: t("Blocos"), link: { to: "/blocks", search: node ? shelfOf(node) : {} } } as const;
	return (
		<Page label={t("Bloco")}>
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
								{t("Editar")}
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
					<Panel title={t("Erros")}>
						{errors.map((code) => (
							<KeyValue key={code} label={<Mono color="t1">{code}</Mono>}>
								<span className="cut" title={errorMeanings[code]} style={{ color: "var(--t3)" }}>
									{retryable.includes(code) ? t("tenta de novo") : t("para")}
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
			<Ports name={t("Entra")} side="left" ports={into} />
			<Ports name={t("Sai")} side="right" ports={out} />
		</section>
	);
}

function Ports({ name, side, ports }: { name: string; side: "left" | "right"; ports: Port[] }) {
	return (
		<>
			<h3>{name}</h3>
			{ports.length === 0 && <div className="plug-port" style={{ color: "var(--t3)" }}>{t("nada")}</div>}
			{ports.map((port) => (
				<div key={port.name} className={`plug-port ${side}`} title={port.about}>
					<Mark color={port.required ? (side === "left" ? "data" : "green") : "port"} size={12} />
					<span className="m cut">{port.name}</span>
					<span className="m cut" style={{ color: "var(--t3)", flex: "none", maxWidth: "50%" }}>
						{port.type}
						{!port.required && t(", opcional")}
					</span>
				</div>
			))}
		</>
	);
}

/** Of a check that ran before: whether it passed, or that the block changed since. */
function Last({ last, ok }: { last: Checked | null | undefined; ok: string }) {
	if (!last) return <Status look="off">{t("nunca rodou")}</Status>;
	if (last.stale) return <Status look="off">{t("mudou desde então")}</Status>;
	return <Status look={last.ok ? "ok" : "fail"}>{last.ok ? ok : (last.failed?.[0] ?? t("falhou"))}</Status>;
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
			return <Status look="run">{total ? t("{count} de {total}", { count: passed + failed, total }) : t("rodando")}</Status>;
		}
		const run = tests.ended[kind];
		if (!run) return before;
		if (run.state === "error") return <Status look="fail">{run.events?.at(-1)?.message ?? t("não rodou")}</Status>;
		return <Status look={run.failed ? "fail" : "ok"}>{run.failed ? t("{failed} falhou de {count}", { failed: run.failed, count: run.passed + run.failed }) : t("{passed} de {passed}", { passed: run.passed })}</Status>;
	};
	return (
		<Panel
			title={t("Ficha")}
			right={
				can.test &&
				kinds.length > 0 && (
					<Button variant="secondary" compact icon="play" disabled={!!tests.running} onClick={() => tests.start(kinds)}>
						{t("Rodar testes")}
					</Button>
				)
			}
		>
			{from?.name && (
				<KeyValue label={t("Vem de")}>
					<Mono>
						{connectorName(from.name)} {from.version}
					</Mono>
				</KeyValue>
			)}
			{facts && (
				<KeyValue label={t("Testes")}>
					{now(
						"cases",
						!cases ? (
							<Status look="off">{t("nenhum")}</Status>
						) : source.kind === "builtin" ? (
							<Status look="ok">{t("{cases} de {cases}", { cases })}</Status>
						) : (
							<Last last={facts.tests?.last} ok={t("{cases} de {cases}", { cases })} />
						),
					)}
				</KeyValue>
			)}
			{properties.map((property, index) => (
				<KeyValue key={property.name} label={t("Regra: {name}", { name: property.name })}>
					{index === 0 && (tests.running === "properties" || tests.ended.properties) ? now("properties", null) : <Mono>{property.holds}</Mono>}
				</KeyValue>
			))}
			{proof && (
				<KeyValue label={t("Prova")}>
					{now("proofs", <Last last={facts?.proved} ok={proof.theorems.length === 1 ? t("1 teorema") : t("{count} teoremas", { count: proof.theorems.length })} />)}
				</KeyValue>
			)}
			{tests.error && (
				<KeyValue label={t("Testes")}>
					<Status look="fail">{tests.error.message}</Status>
				</KeyValue>
			)}
			<KeyValue label={t("Efeito")}>
				<Mono>{node.effects.length ? [...new Set(node.effects.map(effectWord))].join(", ") : t("nenhum")}</Mono>
			</KeyValue>
			{node.leavesAChange && node.usedBy.length > 0 && <Undo uses={node.usedBy} />}
			{(contract.retryable?.length ?? 0) > 0 && (
				<KeyValue label={t("Se falhar")}>
					<Mono>{contract.retries === 0 ? t("não tenta de novo") : t("até {count} tentativas", { count: count((contract.retries ?? TRIES - 1) + 1) })}</Mono>
				</KeyValue>
			)}
			{contract.timeoutMs && (
				<KeyValue label={t("Tempo máximo")}>
					<Mono>{duration(contract.timeoutMs)}</Mono>
				</KeyValue>
			)}
			{node.connections.map((connection) => (
				<KeyValue key={connection.handle} label={t("Conexão")}>
					{source.kind === "project" || source.kind === "builtin" ? (
						<Status look={connection.connected ? "ok" : connection.optional ? "off" : "fail"}>{connection.connected ? connection.provider : connection.optional ? t("{provider}, opcional", { provider: connection.provider }) : t("falta {provider}", { provider: connection.provider })}</Status>
					) : (
						<Mono>{connection.provider}</Mono>
					)}
				</KeyValue>
			))}
			{facts?.handler && (
				<KeyValue label={t("Código")}>
					<Mono>{facts.handler}</Mono>
				</KeyValue>
			)}
		</Panel>
	);
}

/** What the workflows that call it do to take it back. */
function Undo({ uses }: { uses: NodeDetail["usedBy"] }) {
	const undos = new Set(uses.flatMap((use) => use.undo ?? []));
	return (
		<KeyValue label={t("Para desfazer")}>
			<Mono>{undos.size ? [...undos].join(", ") : t("nada")}</Mono>
		</KeyValue>
	);
}

function UsedBy({ uses }: { uses: NodeDetail["usedBy"] }) {
	const all = useQuery(queries.workflows()).data;
	const known = useMemo(() => new Map(all?.map((one) => [one.id, one])), [all]);
	const once = [...new Map(uses.map((use) => [use.workflow, use])).values()];
	return (
		<Panel title={t("Usado em")}>
			{once.map((use) => {
				const workflow = known.get(use.workflow);
				return (
					<Link key={use.workflow} to="/w/$" params={{ _splat: use.workflow }} search={{ block: use.at }} className="tr" style={{ gridTemplateColumns: "170px minmax(0, 1fr)" }}>
						<span className="cut" title={use.workflow}>
							{split(use.workflow).name}
						</span>
						<span style={{ display: "flex" }}>{workflow && <Silhouette shape={shapeOf(workflow, undefined)} />}</span>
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
				<Panel title={t("Ficha")}>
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
