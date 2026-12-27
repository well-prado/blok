import { useQuery } from "@tanstack/react-query";
import { type ReactNode, useState } from "react";
import type { Definition } from "@/api/types";
import { Button, Input, Select } from "@/ds";
import { t } from "@/lib/lang";
import { DataInput, type DataGroup } from "./DataInput";
import { type Schema, edits } from "./api";
import { type Written, entryAt, entryOf, kindOf, rename, write } from "./change";
import { HOWS, parsed, ruleOf, ruleText } from "./values";

export interface FormProps {
	at: string;
	definition: Definition;
	groups: DataGroup[];
	/** `joined`: edits of one field under one name are one step back. */
	onChange: (next: Definition, joined?: string) => void;
	onTry?: () => void;
	trying?: boolean;
	onPickUndo?: () => void;
}

export const FORM_WIDTH = 270;
const MOST = 430;
const ROW = 64;

/** How high a form is. Its list scrolls past `MOST`. */
export function formHeight(rows: number, tall = 0) {
	return Math.min(MOST, rows * ROW + tall) + 56;
}

const record = (value: unknown): Written => (typeof value === "object" && value !== null && !Array.isArray(value) ? (value as Written) : {});

function NameField({ definition, at, onChange }: Pick<FormProps, "definition" | "at" | "onChange">) {
	const { name } = entryAt(definition, at);
	const [text, setText] = useState<string | null>(null);
	const keep = () => {
		if (text?.trim() && text !== name) onChange(rename(definition, at, text.trim().replace(/[^\w-]+/g, "-")));
		setText(null);
	};
	return (
		<form
			onBlur={keep}
			onSubmit={(event) => {
				event.preventDefault();
				keep();
			}}
		>
			<Input label={t("Nome do bloco")} value={text ?? String(name ?? "")} onChange={setText} />
		</form>
	);
}

/** The fields of a list of inputs: the ones its node takes, then whatever else is written. */
function fieldsOf(schema: Schema | undefined, written: Written): { name: string; schema?: Schema; needed: boolean }[] {
	const known = Object.entries(schema?.properties ?? {}).map(([name, one]) => ({ name, schema: one as Schema | undefined, needed: !!schema?.required?.includes(name) }));
	known.sort((a, b) => Number(b.needed || b.name in written) - Number(a.needed || a.name in written));
	const others = Object.keys(written).filter((name) => !schema?.properties?.[name]);
	return [...known, ...others.map((name) => ({ name, schema: undefined, needed: false }))];
}

export const label = (name: string) => name.replaceAll(/[_-]/g, " ").replace(/([a-z])([A-Z])/g, "$1 $2").replace(/^./, (first) => first.toUpperCase());

/** What any step may have, seldom needed: when it runs, for what, how often it tries. */
export function StepMore(p: FormProps & { named?: boolean; children?: ReactNode }) {
	const at = entryOf(p.at);
	const entry = entryAt(p.definition, at);
	const known = useQuery({ ...edits.node(String(entry.node ?? "")), enabled: !!entry.node && !String(entry.node).startsWith("workflows/") }).data;
	const [all, setAll] = useState(false);
	const set = (path: string[], value: unknown) => p.onChange(write(p.definition, at, path, value), `${at} ${path.join(".")}`);
	const undo = Array.isArray(entry.undo) ? (entry.undo as Written[]) : [];
	return (
		<>
			{all && (
				<>
					{p.named && <NameField {...p} at={at} />}
					{p.children}
					<DataInput label={t("Só se")} value={entry.if} type="string" groups={p.groups} onChange={(next) => set(["if"], next)} />
					<DataInput label={t("Para cada")} value={entry.each} groups={p.groups} onChange={(next) => set(["each"], next)} />
					<Input label={t("Tentar de novo")} value={entry.retries === undefined ? "" : String(entry.retries)} placeholder="4" onChange={(text) => set(["retries"], text === "" ? undefined : parsed(text, "integer"))} />
				</>
			)}
			{(all || undo.length > 0 || known?.leavesAChange) && (
				<div className="data-in">
					<span className="field-name">{t("Para desfazer")}</span>
					<Button variant="secondary" compact icon={undo.length ? "undo" : "plus"} onClick={p.onPickUndo}>
						{undo.map((step) => String(step.node ?? step.name)).join(", ") || t("Escolher")}
					</Button>
				</div>
			)}
			{!all && (
				<Button compact icon="down" onClick={() => setAll(true)}>
					{t("Mais campos")}
				</Button>
			)}
		</>
	);
}

function StepForm(p: FormProps) {
	const at = entryOf(p.at);
	const entry = entryAt(p.definition, at);
	const node = String(entry.node ?? "");
	const known = useQuery({ ...edits.node(node), enabled: !!node && !node.startsWith("workflows/") }).data;
	const inputs = record(entry.inputs);
	const fields = fieldsOf(known?.contract.input, inputs);
	const main = fields.filter((field) => field.needed || field.name in inputs);
	const rest = fields.filter((field) => !main.includes(field));
	const set = (path: string[], value: unknown) => p.onChange(write(p.definition, at, path, value), `${at} ${path.join(".")}`);

	const one = (field: { name: string; schema?: Schema; needed: boolean }) => {
		const value = inputs[field.name];
		const nested = record(value);
		// The parameters of a query are fields of their own.
		if (field.name === "params" && (value === undefined || Object.keys(nested).length)) {
			return Object.keys(nested).map((name) => <DataInput key={`params.${name}`} label={label(name)} value={nested[name]} groups={p.groups} onChange={(next) => set(["inputs", "params", name], next ?? "")} />);
		}
		if (field.schema?.enum?.length) {
			const options = field.schema.enum.map((option) => ({ value: String(option), text: String(option) }));
			return <Select key={field.name} label={label(field.name)} value={String(value ?? field.schema.default ?? "")} options={options} onChange={(next) => set(["inputs", field.name], field.schema?.enum?.find((option) => String(option) === next))} />;
		}
		return (
			<DataInput
				key={field.name}
				label={label(field.name)}
				hint={field.schema?.description}
				value={value}
				type={field.schema?.type}
				groups={p.groups}
				long={/^(text|texto|body|html|content|message|prompt|sql)$/i.test(field.name)}
				placeholder={field.schema?.default === undefined ? undefined : JSON.stringify(field.schema.default)}
				onChange={(next) => set(["inputs", field.name], next)}
			/>
		);
	};
	return (
		<Form {...p}>
			<NameField {...p} at={at} />
			{main.map(one)}
			<StepMore {...p}>{rest.map(one)}</StepMore>
		</Form>
	);
}

export function Form({ children, onTry, trying }: FormProps & { children: ReactNode }) {
	return (
		<div className="form">
			<div className="form-list scr" data-scroll style={{ maxHeight: MOST }}>
				{children}
			</div>
			{onTry && (
				<Button variant="secondary" icon="play" disabled={trying} onClick={onTry}>
					{trying ? t("Testando") : t("Testar")}
				</Button>
			)}
		</div>
	);
}

/** One rule in its three parts. A longer one is a text. */
function RuleFields({ value, groups, onChange }: { value: unknown; groups: DataGroup[]; onChange: (text: string) => void }) {
	const [whole, setWhole] = useState(false);
	const rule = value === "" || value === undefined ? { left: "", how: "==", right: "" } : ruleOf(value);
	if (!rule || whole) return <DataInput label={t("Regra")} value={value} type="string" groups={groups} long onChange={(next) => onChange(String(next ?? ""))} />;
	const set = (part: Partial<typeof rule>) => onChange(ruleText({ ...rule, ...part }));
	return (
		<>
			<DataInput label={t("Valor")} value={rule.left} groups={groups} onChange={(next) => set({ left: String(next ?? "") })} />
			<Select label={t("Regra")} value={rule.how} options={[...HOWS, { value: "whole", text: t("Escrever a regra") }]} onChange={(how) => (how === "whole" ? setWhole(true) : set({ how }))} />
			<DataInput label={t("Comparado com")} value={rule.right} type="string" groups={groups} onChange={(next) => set({ right: String(next ?? "") })} />
		</>
	);
}

function DecisionForm(p: FormProps) {
	const at = entryOf(p.at);
	const entry = entryAt(p.definition, at);
	const { onTry: _, ...rest } = p;
	if (!Array.isArray(entry.conditions)) {
		return (
			<Form {...rest}>
				<RuleFields value={entry.if} groups={p.groups} onChange={(text) => p.onChange(write(p.definition, at, ["if"], text), `${at} if`)} />
			</Form>
		);
	}
	const branches = entry.conditions as Written[];
	const set = (next: Written[]) => p.onChange(write(p.definition, at, ["conditions"], next));
	const rules = branches.filter((branch) => "if" in branch);
	return (
		<Form {...rest}>
			{rules.map((branch, index) => (
				// biome-ignore lint/suspicious/noArrayIndexKey: a branch is its place
				<div key={index} className="form" style={index ? { borderTop: "1px solid var(--line)", paddingTop: 10 } : undefined}>
					<RuleFields value={branch.if} groups={p.groups} onChange={(text) => p.onChange(write(p.definition, `${at}/conditions/${index}`, ["if"], text), `${at} if ${index}`)} />
					{rules.length > 1 && (
						<Button compact icon="trash" onClick={() => set(branches.filter((one) => one !== branch))}>
							{t("Tirar esta saída")}
						</Button>
					)}
				</div>
			))}
			<Button compact icon="plus" onClick={() => set([...rules, { if: "", steps: [] }, ...branches.filter((branch) => !("if" in branch))])}>
				{t("Mais uma saída")}
			</Button>
		</Form>
	);
}

function WaitForm(p: FormProps) {
	const entry = entryAt(p.definition, p.at);
	const how = entry.wait;
	const forEvent = typeof how === "object" && how !== null && "event" in how;
	const wait = record(how);
	const set = (value: unknown, joined: string) => p.onChange(write(p.definition, p.at, ["wait"], value), `${p.at} ${joined}`);
	const kind = forEvent ? "event" : "time";
	const { onTry: _, ...rest } = p;
	return (
		<Form {...rest}>
			<NameField {...p} />
			<Select
				label={t("Espera")}
				value={kind}
				options={[
					{ value: "event", text: t("Um evento") },
					{ value: "time", text: t("Um tempo") },
				]}
				onChange={(next) => next !== kind && set(next === "event" ? { event: t("resposta"), timeout: "1d" } : { for: "10m" }, "kind")}
			/>
			{forEvent ? (
				<>
					<DataInput label={t("Evento")} value={wait.event} type="string" groups={p.groups} onChange={(event) => set({ ...wait, event: event ?? "" }, "event")} />
					<DataInput label={t("Prazo")} value={wait.timeout} type="string" groups={p.groups} placeholder="30m" onChange={(timeout) => set({ ...wait, timeout }, "timeout")} />
					<Select
						label={t("Se o prazo passar")}
						value={wait.onTimeout === "continue" ? "continue" : "fail"}
						options={[
							{ value: "fail", text: t("Falhar") },
							{ value: "continue", text: t("Seguir") },
						]}
						onChange={(next) => set({ ...wait, onTimeout: next === "continue" ? "continue" : undefined }, "onTimeout")}
					/>
				</>
			) : (
				<DataInput
					label={t("Quanto")}
					value={typeof how === "object" ? (wait.for ?? wait.until) : how}
					type="string"
					groups={p.groups}
					placeholder="10m"
					onChange={(time) => set(typeof how === "object" ? { ...wait, [wait.until === undefined ? "for" : "until"]: time ?? "" } : (time ?? ""), "time")}
				/>
			)}
		</Form>
	);
}

function FailForm(p: FormProps) {
	const at = entryOf(p.at);
	const entry = entryAt(p.definition, at);
	const { onTry: _, ...rest } = p;
	const set = (name: string, value: unknown) => p.onChange(write(p.definition, at, [name], value), `${at} ${name}`);
	return (
		<Form {...rest}>
			<Input label={t("Erro")} value={String(entry.fail ?? "")} onChange={(text) => set("fail", text)} />
			<DataInput label={t("Mensagem")} value={entry.message} type="string" groups={p.groups} long onChange={(value) => set("message", value)} />
			<DataInput label={t("Só se")} value={entry.if} type="string" groups={p.groups} onChange={(value) => set("if", value)} />
		</Form>
	);
}

const METHODS = ["GET", "POST", "PUT", "PATCH", "DELETE"].map((value) => ({ value, text: value }));

/** What starts the workflow, and what it answers. */
export function StartForm(p: FormProps) {
	const kinds = Object.keys(p.definition.trigger ?? {});
	const kind = kinds[Number(p.at.slice(6))] ?? kinds[0] ?? "";
	const trigger = record(p.definition.trigger[kind]);
	const { onTry: _, ...rest } = p;
	const set = (name: string, value: unknown) => p.onChange(write(p.definition, "", ["trigger", kind, name], value), `start ${name}`);
	const text = (name: string, title: string, placeholder?: string) => <Input key={name} label={title} value={String(trigger[name] ?? "")} placeholder={placeholder} onChange={(value) => set(name, value || undefined)} />;
	const guarded = kind === "http" || kind === "mcp";
	const rules = useQuery({ ...edits.rules(), enabled: guarded }).data ?? [];
	const auth = record(trigger.auth);
	/** A rule that checks somebody needs to know who it is. */
	const follow = (name: string) => set("auth", { ...auth, mode: rules.find((rule) => rule.name === name)?.open ? (auth.mode ?? "public") : "required", access: name });
	const answers = kind === "http" || kind === "mcp" || !kind;
	return (
		<Form {...rest}>
			{kind === "http" && (
				<>
					<Select label={t("Método")} value={String(trigger.method ?? "GET")} options={METHODS} onChange={(value) => set("method", value)} />
					{text("path", t("Caminho"), t("/pedidos"))}
				</>
			)}
			{guarded && (
				<Select
					label={t("Quem pode chamar")}
					value={String(auth.mode ?? "public")}
					options={[
						{ value: "public", text: t("Qualquer um") },
						{ value: "optional", text: t("Qualquer um, e sei quem entrou") },
						{ value: "required", text: t("Só quem entrou") },
					]}
					onChange={(mode) => set("auth", { ...auth, mode })}
				/>
			)}
			{guarded && rules.length > 0 && <Select label={t("Regra de acesso")} value={String(auth.access ?? "")} options={rules.map(({ name }) => ({ value: name, text: name }))} onChange={follow} />}
			{kind === "cron" && text("schedule", t("Quando"), "0 9 * * *")}
			{(kind === "queue" || kind === "stream") && text("name", kind === "queue" ? t("Fila") : "Stream")}
			{kind === "stream" && text("group", t("Grupo"))}
			{kind === "channel" && <Input label={t("Canal")} value={list(trigger.on)} onChange={(value) => set("on", value.split(/\s*,\s*/).filter(Boolean))} />}
			{kind === "mcp" && text("description", t("Para que serve"))}
			<Input label={t("O que faz")} mono={false} value={String(p.definition.description ?? "")} onChange={(value) => p.onChange(write(p.definition, "", ["description"], value || undefined), "description")} />
			{answers && <DataInput label={t("Resposta")} value={p.definition.result} groups={p.groups} long onChange={(value) => p.onChange(write(p.definition, "", ["result"], value), "result")} />}
		</Form>
	);
}

const list = (value: unknown) => (Array.isArray(value) ? value.join(", ") : String(value ?? ""));

export function BlockForm(p: FormProps) {
	if (p.at.startsWith("start:")) return <StartForm {...p} />;
	const entry = entryAt(p.definition, entryOf(p.at));
	if (p.at.endsWith("/if")) return <DecisionForm {...p} />;
	switch (kindOf(entry)) {
		case "conditions":
			return <DecisionForm {...p} />;
		case "wait":
			return <WaitForm {...p} />;
		case "fail":
			return <FailForm {...p} />;
		default:
			return <StepForm {...p} />;
	}
}

/** How many fields a form shows, to give it room on the canvas. */
export function rowsOf(definition: Definition, at: string, node?: Schema, rules = 0): number {
	if (at.startsWith("start:")) return ("http" in definition.trigger ? 5 : 3) + (rules ? 1 : 0);
	const entry = entryAt(definition, entryOf(at));
	if (at.endsWith("/if")) return 3;
	switch (kindOf(entry)) {
		case "conditions":
			return 0.7 + 3 * (entry.conditions as Written[]).filter((branch) => "if" in branch).length;
		case "wait":
			return typeof entry.wait === "object" && entry.wait && "event" in entry.wait ? 5 : 3;
		case "fail":
			return 4;
		default: {
			const inputs = record(entry.inputs);
			const params = Object.keys(record(inputs.params)).length;
			const shownFields = fieldsOf(node, inputs).filter((field) => field.name !== "params" && (field.needed || field.name in inputs)).length;
			return 1.7 + shownFields + params + (entry.undo ? 1 : 0.7);
		}
	}
}

