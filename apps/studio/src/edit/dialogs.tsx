import type { Definition } from "@/api/types";
import { Button, Code, Dialog, Mark, Mono, type Tone } from "@/ds";
import type { Conflict } from "./useDraft";
import { readText, textOf } from "./useDraft";
import type { Problem, QueryEdits } from "./api";
import { type Difference, differences } from "./change";
import { diff } from "./lines";
import { say } from "./words";

const SAID: Record<Difference["how"], [Tone, string]> = { new: ["green", "novo bloco"], changed: ["data", "mudou"], gone: ["red", "saiu"] };
const MOST = 12;

function Line({ color, name, children, tone = "t3" }: { color: Tone; name: string; children: string; tone?: Tone }) {
	return (
		<div style={{ display: "flex", alignItems: "center", gap: 12, minHeight: 34 }}>
			<Mark color={color} />
			<span className="cut" style={{ flex: "0 1 auto", minWidth: 60 }}>
				{name}
			</span>
			<span className="cut" style={{ marginLeft: "auto", maxWidth: 280 }} title={children}>
				<Mono color={tone} size={13}>
					{children}
				</Mono>
			</span>
		</div>
	);
}

/** What goes to the file, block by block, before it goes. */
export function SaveDialog(p: { name: string; saved: Definition | null; now: Definition; queries: QueryEdits; busy: boolean; onSave: () => void; onClose: () => void }) {
	const list = p.saved ? differences(p.saved, p.now) : [];
	const short = (text = "") => (text.length > 24 ? `${text.slice(0, 23)}…` : text);
	return (
		<Dialog
			title={`Salvar ${p.name}`}
			onClose={p.onClose}
			onSubmit={p.onSave}
			actions={
				<>
					<Button onClick={p.onClose}>Cancelar</Button>
					<Button submit variant="primary" disabled={p.busy}>
						Salvar
					</Button>
				</>
			}
		>
			{!p.saved && <Line color="green" name={p.name}>{`novo, com ${p.now.steps.length === 1 ? "1 bloco" : `${p.now.steps.length} blocos`}`}</Line>}
			{list.slice(0, MOST).map((one) => (
				<Line key={`${one.how}${one.name}`} color={SAID[one.how][0]} name={one.name}>
					{one.from !== undefined && one.to !== undefined && one.how === "changed" ? `${short(one.from)} → ${short(one.to)}` : SAID[one.how][1]}
				</Line>
			))}
			{list.length > MOST && <Line color="t3" name={`mais ${list.length - MOST}`}>{""}</Line>}
			{Object.entries(p.queries).map(([name, one]) => (
				<Line key={name} color={one.base === null ? "green" : "data"} name={name}>
					{one.base === null ? "consulta nova" : "consulta mudou"}
				</Line>
			))}
			{p.saved && !list.length && !Object.keys(p.queries).length && <Line color="data" name="A ordem dos blocos">mudou</Line>}
		</Dialog>
	);
}

/** A file with an error would keep the app from loading it: it stays a draft. */
export function BlockedDialog(p: { problems: Problem[]; onSee: () => void; onClose: () => void }) {
	return (
		<Dialog
			title="Ainda não dá para salvar"
			onClose={p.onClose}
			onSubmit={p.onSee}
			actions={
				<Button submit variant="primary">
					Ver no canvas
				</Button>
			}
		>
			{p.problems.slice(0, MOST).map((problem, index) => (
				// biome-ignore lint/suspicious/noArrayIndexKey: two problems may say the same
				<Line key={index} color="red" tone="rtxt" name={problem.step ?? "início"}>
					{say(problem)}
				</Line>
			))}
		</Dialog>
	);
}

export function ConflictDialog({ conflict, mine, queries, onTake }: { conflict: Conflict; mine: Definition; queries: QueryEdits; onTake: (whose: "mine" | "theirs") => void }) {
	const theirs = readText(conflict.why === "draft" ? (conflict.theirs.draft?.text ?? conflict.theirs.text) : conflict.theirs.text);
	const { query } = conflict;
	const lines = query ? diff(query.text ?? "", queries[query.name]?.text ?? "") : theirs ? diff(textOf(theirs), textOf(mine)) : [];
	return (
		<Dialog
			title={query ? `A consulta ${query.name} mudou fora daqui` : conflict.why === "draft" ? "Outra janela mudou isto" : theirs ? "O arquivo mudou fora daqui" : "O arquivo saiu do projeto"}
			width={600}
			onClose={() => onTake("mine")}
			onSubmit={() => onTake("theirs")}
			actions={
				<>
					<Button onClick={() => onTake("mine")}>Ficar com o meu</Button>
					<Button submit variant="primary">
						{conflict.why === "draft" ? "Usar o da outra" : "Usar o do arquivo"}
					</Button>
				</>
			}
		>
			<div className="whole sel" style={{ height: "auto", maxHeight: 320 }}>
				<Code lines={lines} />
			</div>
		</Dialog>
	);
}

export function ConfirmDialog({ effects, onYes, onClose }: { effects: { step: string; node: string; effects: string[] }[]; onYes: () => void; onClose: () => void }) {
	const WORDS: Record<string, string> = { payment: "cobra de verdade", money: "mexe com dinheiro", email: "manda mensagem", http: "chama outro serviço", network: "chama outro serviço", queue: "põe na fila", sms: "manda mensagem" };
	return (
		<Dialog
			title="Isto age fora do app"
			onClose={onClose}
			onSubmit={onYes}
			actions={
				<>
					<Button onClick={onClose}>Cancelar</Button>
					<Button submit variant="primary">
						Rodar assim mesmo
					</Button>
				</>
			}
		>
			{effects.map((one) => (
				<Line key={one.step} color="amber" name={one.step.split(":").pop() ?? one.step}>
					{one.step.includes("undo:") ? "só se for desfazer" : [...new Set(one.effects.map((effect) => WORDS[effect] ?? effect))].join(", ")}
				</Line>
			))}
		</Dialog>
	);
}
