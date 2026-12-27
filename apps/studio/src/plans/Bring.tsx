import { useQuery } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import { useCan } from "@/api/hooks";
import { type Plan, planQueries } from "@/api/plans";
import type { NodeRow } from "@/api/types";
import { connectorName } from "@/blocks/words";
import { Button } from "@/ds";
import { t } from "@/lib/lang";
import { type Choices, PlanDialog } from "./PlanDialog";

type Ask = Parameters<typeof PlanDialog>[0]["ask"];

/** The button that brings something into the project, and the dialog that shows it first. */
function Bring({ title, ask, choices, onDone, children }: { title: string; ask: Ask; choices?: Choices; onDone?: (plan: Plan) => void; children: ReactNode }) {
	const [open, setOpen] = useState(false);
	return (
		<>
			<Button variant="primary" icon="plus" onClick={() => setOpen(true)}>
				{children}
			</Button>
			{open && <PlanDialog title={title} ask={ask} choices={choices} onDone={onDone} onClose={() => setOpen(false)} />}
		</>
	);
}

/** Brings one node, or the whole block it is a part of. */
export function BringNode({ node, title, onDone }: { node: NodeRow; title: string; onDone?: () => void }) {
	const can = useCan();
	if (!can.build || !node.add) return null;
	if (node.source.kind === "block") return <BringPack name={node.source.name ?? ""} onDone={onDone} />;
	return (
		<Bring title={t("Trazer {title}", { title })} ask={{ do: "addNode", node: node.id }} onDone={onDone}>
			{t("Trazer")}
		</Bring>
	);
}

/** Brings a connector with all its nodes, or one of BLOK's own blocks. */
export function BringPack({ name, onDone }: { name: string; onDone?: () => void }) {
	const can = useCan();
	const shelf = useQuery({ ...planQueries.shelf(), enabled: !!can.build }).data;
	const block = shelf?.blocks.find((one) => one.name === name);
	const pack = block ?? shelf?.connectors.find((one) => one.name === name);
	if (!can.build || !pack || pack.has) return null;
	const title = connectorName(name);
	return (
		<Bring title={t("Trazer {title}", { title })} ask={block ? { do: "addBlock", name } : { do: "addConnector", name }} choices={block && { adapters: block.adapters, with: block.with }} onDone={onDone}>
			{t("Trazer {title}", { title })}
		</Bring>
	);
}
