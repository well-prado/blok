import { useQuery } from "@tanstack/react-query";
import { useDeferredValue, useMemo, useState } from "react";
import { idPath, v1 } from "@/api/client";
import { queries } from "@/api/hooks";
import type { Definition } from "@/api/types";
import { iconOf } from "@/canvas/graph";
import { namedHere, nodeName } from "@/blocks/names";
import { Button, Empty, Icon, type IconName, Keys, Search, Skeleton, Tile, cx } from "@/ds";
import { plain } from "@/find/rows";
import { title } from "@/lib/format";
import { MOD } from "@/find/Shortcuts";
import { t } from "@/lib/lang";
import { family, split } from "@/lib/names";
import { useSay } from "@/shell/Toasts";
import { type NodeDetail, type NodeInfo, type Schema, edits } from "./api";
import { type Written, freeName } from "./change";
import type { Contract } from "./statuses";

export const PICKER = { w: 520, h: 500 };

/** An entry, and what its node says of itself: the start answers for its errors. */
export interface Made {
	entry: Written;
	contract?: Contract;
}

interface Choice {
	id: string;
	icon: IconName;
	title: string;
	sub: string;
	words: string;
	/** Why it cannot go in as it is. */
	lacks?: string;
	add?: string;
	make: (definition: Definition) => Made | Promise<Made>;
}

/** What BLOK itself does, without a node. */
const FLOW: Choice[] = [
	{ id: "+if", icon: "branch", title: t("Regra"), sub: t("se, senão"), words: t("regra se senão if condição decisão"), make: () => ({ entry: { conditions: [{ if: "", steps: [] }] } }) },
	{ id: "+wait", icon: "clock", title: t("Espera"), sub: t("evento ou tempo"), words: t("espera esperar evento tempo wait aguardar"), make: (d) => ({ entry: { name: freeName(d, t("espera")), wait: { event: t("resposta"), timeout: "1d" } } }) },
	{ id: "+fail", icon: "x", title: t("Parar com erro"), sub: t("erro"), words: t("parar erro falhar fail recusar"), make: () => ({ entry: { fail: t("recusado"), message: t("Não deu para seguir") } }) },
];

/** The first ones, before a person writes a word. */
const FIRST = ["db/query@1", "db/write@1", "http/request@1", "queue/enqueue@1", "render/template@1", "data/map@1"];

/** Clearer here than the names of the blocks' page, where the family stands beside each. */
const FIRST_NAMES: Record<string, string> = { "db/query@1": t("Ler do banco"), "db/write@1": t("Gravar no banco"), "http/request@1": t("Pedido HTTP") };
const nameOf = (id: string, own = id) => FIRST_NAMES[id] ?? title(nodeName({ id, title: own }));

/** The fields a node cannot do without, empty: the check then says which are missing. */
function firstInputs(input: Schema | undefined): Written {
	const fields = (input?.required ?? []).flatMap((name) => {
		const one = input?.properties?.[name];
		const value = one?.default ?? one?.enum?.[0];
		// A field nobody filled is missing, and the check says so: an empty text would pass for one.
		return value === undefined ? [] : [[name, value]];
	});
	return Object.fromEntries(fields);
}

export async function stepOf(definition: Definition, node: string): Promise<Made> {
	const known = node.startsWith("workflows/") ? undefined : await v1<NodeDetail>(`/nodes/${idPath(node)}`).catch(() => undefined);
	const last = node.split("/").pop()?.split("@")[0] ?? node;
	return { entry: { name: freeName(definition, last), node, inputs: firstInputs(known?.contract.input) }, contract: known?.contract };
}

function choiceOf(node: NodeInfo): Choice {
	// One the node works without is not missing, nor one nobody could look for.
	const missing = node.connections.find((one) => one.connected === false && !one.optional);
	return {
		id: node.id,
		icon: iconOf(node.id),
		title: nameOf(node.id, node.title),
		sub: node.add ? t("{family}, fora do projeto", { family: node.family }) : missing ? t("falta {provider}", { provider: missing.provider }) : node.family,
		words: "",
		lacks: node.add ? "add" : missing?.provider,
		add: node.add,
		make: (definition) => stepOf(definition, node.id),
	};
}

/** Where a block is chosen: it opens on the canvas, in the place the block will have. */
export function Picker({ definition, own, only, onChoose, onAsk, onClose }: { definition: Definition; own?: string; only?: "step"; onChoose: (made: Made) => void; onAsk?: (words: string) => void; onClose: () => void }) {
	const [words, setWords] = useState("");
	const asked = useDeferredValue(words.trim());
	const found = useQuery(edits.nodes(asked));
	const workflows = useQuery(queries.workflows()).data;
	const [busy, setBusy] = useState<string | null>(null);
	const say = useSay();

	const choices = useMemo(() => {
		const low = asked.toLowerCase();
		const nodes = found.data?.nodes ?? [];
		const flow = only === "step" ? [] : FLOW.filter((one) => !low || one.words.includes(low) || one.title.toLowerCase().includes(low));
		const said = plain(asked).split(/\s+/);
		const has = (name: string) => low !== "" && said.every((word) => plain(name).includes(word));
		const named = [...new Set([...Object.keys(FIRST_NAMES).filter((id) => has(nameOf(id))), ...namedHere(has)])];
		const calls = (low ? (workflows ?? []) : [])
			.filter((one) => one.id !== own && one.id.toLowerCase().includes(low))
			.slice(0, 6)
			.map((one): Choice => ({ id: one.id, icon: "flow", title: split(one.id).name, sub: t("workflow de {value}", { value: family(one.id) }), words: "", make: (d) => stepOf(d, one.id) }));
		const listed = nodes.map(choiceOf);
		const extra = named.filter((id) => !nodes.some((node) => node.id === id)).map((id): Choice => ({ id, icon: iconOf(id), title: nameOf(id), sub: family(id), words: "", make: (d) => stepOf(d, id) }));
		if (!low) {
			// An app has hundreds of its own: the ones any workflow starts with come before them.
			const own = listed.filter((one) => nodes.find((node) => node.id === one.id)?.source.kind === "project");
			const mine = [...own.filter((one) => !one.lacks), ...own.filter((one) => one.lacks)];
			const first = FIRST.map((id): Choice => ({ id, icon: iconOf(id), title: nameOf(id), sub: family(id), words: "", make: (d) => stepOf(d, id) }));
			const rest = listed.filter((one) => !mine.includes(one) && !FIRST.includes(one.id) && !one.add);
			return [...first, ...flow, ...mine, ...rest];
		}
		return [...flow, ...extra, ...listed.filter((one) => !one.add), ...calls, ...listed.filter((one) => one.add)];
	}, [asked, found.data, workflows, own, only]);

	const choose = async (choice: Choice) => {
		if (choice.add) {
			navigator.clipboard.writeText(choice.add).then(
				() => say({ text: t("Comando para trazer o bloco copiado") }),
				() => say({ text: choice.add }),
			);
			return;
		}
		setBusy(choice.id);
		onChoose(await choice.make(definition));
	};
	return (
		<section className="pan picker" aria-label={t("Escolher um bloco")}>
			<div style={{ display: "flex", gap: 8 }}>
				<Search
					value={words}
					onChange={setWords}
					placeholder={onAsk && t("Buscar ou pedir")}
					width="100%"
					autoFocus
					onKeyDown={(event) => {
						if (event.key === "Escape") {
							event.stopPropagation();
							onClose();
						}
						if (event.key !== "Enter") return;
						if (onAsk && (event.metaKey || event.ctrlKey)) return onAsk(words.trim());
						if (asked !== words.trim() || found.isPlaceholderData) return;
						const [first] = choices;
						if (first) choose(first);
						else if (onAsk && !found.isPending) onAsk(asked);
					}}
				/>
				<Button icon="x" label={t("Fechar")} onClick={onClose} />
			</div>
			<div className="picker-list scr" data-scroll>
				{found.isPending && !choices.length && [0, 1, 2, 3].map((index) => <Skeleton key={index} width="100%" height={60} radius={12} />)}
				{choices.map((choice) => (
					<button key={choice.id} type="button" className={cx("bk choice", choice.lacks && "far")} disabled={busy !== null} title={choice.id.startsWith("+") ? undefined : choice.id} onClick={() => choose(choice)}>
						<span className={cx("pt", !choice.lacks && "lit")} />
						<Tile icon={choice.icon} />
						<span style={{ minWidth: 0 }}>
							<span className="cut" style={{ display: "block", fontSize: 15, lineHeight: "20px", fontWeight: 500 }}>
								{choice.title}
							</span>
							<span className="m node-ref cut" style={{ display: "block" }}>
								{choice.sub}
							</span>
						</span>
					</button>
				))}
			</div>
			{!found.isPending && !choices.length && <Empty shape="hb" scale={0.9} title={t("Nenhum bloco com esse nome")} />}
			{found.data?.catalog === "loading" && asked && (
				<span style={{ display: "flex", gap: 8, alignItems: "center", fontSize: 13, color: "var(--t3)" }}>
					<Icon name="refresh" size={14} /> {t("Lendo o catálogo")}
				</span>
			)}
			{onAsk && words.trim() && (
				<button type="button" className="it picker-ask" onClick={() => onAsk(words.trim())}>
					<Icon name="pen" />
					<span className="cut" style={{ flex: 1 }}>
						{t("Pedir em palavras: “{words}”", { words: words.trim() })}
					</span>
					<Keys keys={[MOD, "↵"]} />
				</button>
			)}
		</section>
	);
}
