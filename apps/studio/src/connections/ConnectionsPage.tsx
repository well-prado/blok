import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { useCan } from "@/api/hooks";
import { Button, Cap, CapGrid, Empty, Search, Skeleton } from "@/ds";
import { t } from "@/lib/lang";
import { Header, Page, Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { type Connection, type Service, useAccountOf, useAsked, useConnections } from "./api";
import { AccountForm } from "./AccountForm";
import { Choose } from "./Choose";
import { ConnectionDialog } from "./ConnectionDialog";
import { ConnectionForm } from "./ConnectionForm";
import { freeName, iconOf, serviceName, stateOf, subOf } from "./words";
import "./connections.css";

export interface ConnectionsSearch {
	/** The connection that is open. */
	open?: string;
	/** The list of services, open. */
	new?: boolean;
}

type Making = { step: "choose" } | { step: "fields"; service: Service | null };

export function ConnectionsPage({ search }: { search: ConnectionsSearch }) {
	const go = useNavigate();
	const list = useConnections();
	const [words, setWords] = useState("");
	const [making, setMaking] = useState<Making | null>(null);
	const all = list.data?.connections ?? [];
	const can = list.data?.can ?? { write: false, connect: false };
	const now: Making | null = making ?? (search.new && can.write ? { step: "choose" } : null);
	const open = all.find((one) => one.name === search.open);
	const typed = words.trim().toLowerCase();
	const shown = all.filter((one) => `${one.name} ${one.provider ?? ""} ${one.account ?? ""}`.toLowerCase().includes(typed));
	const show = (name?: string) => {
		setMaking(null);
		go({ to: "/connections", search: { open: name }, replace: !name });
	};
	const add = can.write && (
		<Button variant="primary" icon="plus" onClick={() => setMaking({ step: "choose" })}>
			{t("Conectar")}
		</Button>
	);

	return (
		<Page label={t("Conexões")}>
			<Header title={t("Conexões")} />
			<div className="page-body scr">
				{list.isError && !list.data ? (
					<Trouble error={list.error} retry={list.refetch} />
				) : list.data && !all.length ? (
					<div className="page-mid">
						<Empty shape="bb" title={t("Nada conectado")} action={add} />
					</div>
				) : (
					<>
						<div className="bar">
							<Search value={words} onChange={setWords} placeholder={t("Buscar conexão")} />
							<span style={{ flex: 1 }} />
							{add}
						</div>
						{list.data && !shown.length ? (
							<div className="page-mid">
								<Empty shape="bb" title={t("Nenhuma com esse nome")} action={<Button onClick={() => setWords("")}>{t("Limpar busca")}</Button>} />
							</div>
						) : (
							<CapGrid label={t("Conexões")}>
								{list.data
									? shown.map((one) => <Card key={one.name} connection={one} />)
									: [1, 2, 3, 4, 5, 6].map((one) => <Skeleton key={one} width="100%" height={64} radius={13} />)}
							</CapGrid>
						)}
					</>
				)}
			</div>
			{open && !now && <Open connection={open} can={can} onClose={() => show()} />}
			{now?.step === "choose" && (
				<Choose connections={all} onOpen={show} onService={(service) => setMaking({ step: "fields", service })} onOther={() => setMaking({ step: "fields", service: null })} onClose={() => show()} />
			)}
			{now?.step === "fields" && <New service={now.service} taken={all.map((one) => one.name)} onClose={() => show()} onDone={show} />}
		</Page>
	);
}

function Card({ connection }: { connection: Connection }) {
	const { port } = stateOf(connection.state);
	return <Cap icon={iconOf(connection.name, connection.provider)} name={connection.name} sub={subOf(connection)} port={port} trouble={port === "red"} link={{ to: "/connections", search: { open: connection.name } }} />;
}

/** A connection nobody gave yet holds no field: its service says which ones it asks for. */
function Open({ connection, can, onClose }: { connection: Connection; can: { write: boolean; connect: boolean }; onClose: () => void }) {
	const told = useAsked(connection.provider, undefined, connection.kind === "fields" && connection.state === "missing" && !connection.asks.length);
	const asks = connection.asks.length ? connection.asks : told.asks;
	return <ConnectionDialog key={connection.name} connection={{ ...connection, asks }} can={can} onClose={onClose} />;
}

function New({ service, taken, onClose, onDone }: { service: Service | null; taken: string[]; onClose: () => void; onDone: (name: string) => void }) {
	const { asks, reading } = useAsked(service?.provider ?? null, service?.node, !!service);
	const sign = useAccountOf(service?.name, useCan().edit);
	const [byKey, setByKey] = useState(false);
	const say = useSay();
	if (reading || sign.reading) return null;
	if (service && sign.account && !byKey) {
		return (
			<AccountForm title={serviceName(service.name)} connector={service.name} account={sign.account} name={freeName(service.name, taken)} taken={taken} onKey={() => setByKey(true)} onClose={onClose} />
		);
	}
	return (
		<ConnectionForm
			title={service ? serviceName(service.name) : t("Outro serviço")}
			name={service ? freeName(service.name, taken) : ""}
			isNew
			taken={taken}
			asks={asks}
			onClose={onClose}
			onDone={(name) => {
				say({ text: t("{name} guardada", { name }) });
				onDone(name);
			}}
		/>
	);
}
