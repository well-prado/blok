import { useMutation } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import type { ApiError } from "@/api/client";
import type { Definition } from "@/api/types";
import { Canvas, type Insets } from "@/canvas/Canvas";
import { entriesOf, infoOf } from "@/canvas/entries";
import { type Block, buildGraph } from "@/canvas/graph";
import type { Opened } from "@/canvas/sizes";
import { Button, Icon, Toast } from "@/ds";
import { textOf } from "@/edit/useDraft";
import { t } from "@/lib/lang";
import { PlanDialog } from "@/plans/PlanDialog";
import { Page } from "@/shell/Page";
import { type Needs, type Proposal, askFor } from "./api";
import type { Asking } from "./door";
import { compare, settle, signsOf } from "./compare";
import { isOfTheAccount, why } from "./words";

const INSETS: Insets = { top: 84, right: 28, left: 28, bottom: 120 };
/** How long `blokctl dev` takes to load what was just brought. */
const LOADED = 2_500;

interface Answer {
	words: string;
	proposal?: Proposal;
	needs?: Needs["needs"];
}

/**
 * Asking for a workflow in words. What comes is drawn over the workflow, and stays only here until the person takes it:
 * then it is one change of the draft, which they may undo, and which still has to be saved.
 */
export function AskView(p: { id: string; name: string; file: string; definition: Definition; asking: Asking; header: ReactNode; onTake: (next: Definition) => void; onClose: () => void }) {
	const { id, definition } = p;
	const [words, setWords] = useState(p.asking.words ?? "");
	// Asked for again from the search: the new words take the place of the ones in the field.
	const [given, setGiven] = useState(p.asking);
	if (given !== p.asking) {
		setGiven(p.asking);
		if (p.asking.words) setWords(p.asking.words);
	}
	const [answer, setAnswer] = useState<Answer | null>(null);
	const [bringing, setBringing] = useState(false);
	const [openId, setOpenId] = useState<string | null>(null);
	const [hovered, setHovered] = useState<string | null>(null);
	const stop = useRef<AbortController | null>(null);
	const field = useRef<HTMLInputElement>(null);
	const go = useNavigate();
	useEffect(() => () => stop.current?.abort(), []);
	// biome-ignore lint/correctness/useExhaustiveDependencies: each time it is asked for, the field is where to write
	useEffect(() => field.current?.focus(), [p.asking]);

	const drawn = answer?.proposal?.definition ?? definition;
	const asking = useMutation<Proposal | Needs, ApiError, { words: string; after?: number }>({
		mutationFn: async ({ words: asked, after }) => {
			const turn = new AbortController();
			stop.current = turn;
			if (after) await new Promise((done) => setTimeout(done, after));
			turn.signal.throwIfAborted();
			return askFor({ file: p.file, text: textOf(drawn), words: asked }, turn.signal);
		},
		onSuccess: (came, { words: asked }) => {
			setOpenId(null);
			if (came.needs) setAnswer((before) => ({ ...before, words: asked, needs: came.needs }));
			else setAnswer({ words: asked, proposal: { ...came, definition: settle(definition, came.definition) } });
		},
		onSettled: () => setTimeout(() => field.current?.focus()),
	});
	const halt = () => {
		stop.current?.abort();
		asking.reset();
	};
	const proposal = answer?.proposal;
	const asked = words.trim();
	// A second ask that came to nothing leaves the first one: with the field empty it can still be taken.
	const isAnswered = !!proposal && (!asked || (!answer?.needs && asked === answer?.words));

	const isBlank = !Object.keys(drawn.trigger).length && !drawn.steps.length && !drawn.input;
	const graph = useMemo(() => buildGraph({ workflow: infoOf(id, drawn), definition: drawn, entries: entriesOf(drawn) }), [id, drawn]);
	const compared = useMemo(() => compare(definition, drawn), [definition, drawn]);
	const signs = useMemo(() => signsOf(graph, compared, proposal?.problems ?? []), [graph, compared, proposal]);
	const opened = (block: Block): Opened => ({
		facts: [...(block.when ? [{ label: t("só se"), text: block.when }] : []), ...block.fields.map(([label, text]) => ({ label, text })), ...(block.undo ? [{ label: t("para desfazer"), text: block.undo }] : [])],
	});

	const submit = () => {
		if (asking.isPending) return;
		if (isAnswered) return p.onTake(proposal.definition);
		if (asked) asking.mutate({ words: asked });
	};
	const leave = () => (asking.isPending ? halt() : p.onClose());
	const { error } = asking;
	const needs = !asking.isPending && answer?.needs;
	const isSame = isAnswered && !compared.all.length && JSON.stringify(definition) === JSON.stringify(proposal.definition);

	return (
		<Page label={p.name}>
			{!isBlank && <Canvas graph={graph} play={null} at={null} now={0} insets={INSETS} openId={openId} opened={opened} onOpen={setOpenId} hovered={hovered} onHover={setHovered} signs={signs} />}
			{p.header}
			<div className="foot foot-mid" style={{ gap: 12 }}>
				{error && !asking.isPending && (
					<Toast
						color="red"
						action={
							isOfTheAccount(error.code) && (
								<Button compact variant="secondary" onClick={() => go({ to: "/settings" })}>
									{t("Ajustes")}
								</Button>
							)
						}
					>
						<span className="ask-said" title={error.message}>
							{why(error)}
						</span>
					</Toast>
				)}
				{needs && (
					<Toast
						color="amber"
						action={
							<Button compact variant="secondary" icon="plus" onClick={() => setBringing(true)}>
								{t("Trazer")}
							</Button>
						}
					>
						{t("Falta")} <span className="m">{needs.name}</span>
					</Toast>
				)}
				{isAnswered && !asking.isPending && compared.gone.length > 0 && (
					<Toast color="red">
						<span className="ask-said">{`${compared.gone.length === 1 ? t("Sai|removes") : t("Saem")} ${compared.gone.join(", ")}`}</span>
					</Toast>
				)}
				<form
					className="pan ask"
					onSubmit={(event) => {
						event.preventDefault();
						submit();
					}}
					onKeyDown={(event) => {
						if (event.key !== "Escape") return;
						event.preventDefault();
						leave();
					}}
				>
					<span className="ask-pen">
						<Icon name="pen" size={18} />
					</span>
					<input
						ref={field}
						aria-label={t("Pedir em palavras")}
						placeholder={isBlank ? t("Quando chegar um pedido, avise no Slack") : t("O que muda?")}
						value={words}
						maxLength={4000}
						// biome-ignore lint/a11y/noAutofocus: it was opened to write in
						autoFocus
						readOnly={asking.isPending}
						onChange={(event) => setWords(event.target.value)}
					/>
					{asking.isPending ? (
						<>
							<span role="status" className="ask-wait">
								{t("Pensando")}
							</span>
							<Button onClick={halt}>{t("Parar")}</Button>
						</>
					) : (
						<>
							<Button onClick={p.onClose}>{proposal ? t("Descartar") : t("Cancelar")}</Button>
							{isAnswered ? (
								<Button submit variant="primary" icon="check" disabled={isSame}>
									{isSame ? t("Nada muda") : compared.adds ? t("Aceitar {what}", { what: compared.adds === 1 ? t("1 bloco") : t("{adds} blocos", { adds: compared.adds }) }) : t("Aceitar")}
								</Button>
							) : (
								<Button submit variant="primary" disabled={!asked}>
									{t("Pedir")}
								</Button>
							)}
						</>
					)}
				</form>
			</div>
			{bringing && answer?.needs && (
				<PlanDialog
					title={t("Trazer {name}", { name: answer.needs.name })}
					ask={answer.needs.kind === "connector" ? { do: "addConnector", name: answer.needs.name } : { do: "addNode", node: answer.needs.name }}
					onClose={() => setBringing(false)}
					onDone={() => {
						setBringing(false);
						asking.mutate({ words: answer.words, after: LOADED });
						setAnswer({ ...answer, needs: undefined });
					}}
				/>
			)}
		</Page>
	);
}
