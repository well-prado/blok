import { type ReactNode, useState } from "react";
import type { Definition } from "@/api/types";
import { Button, Icon, MenuItem, type Place, Popover, Switch, below } from "@/ds";
import { t } from "@/lib/lang";
import { type Written, isRecord } from "./change";
import { type Field, type FieldEdit, type Where, addField, bringFields, fieldsIn, needField, optionsField, removeField, renameField, typeField, typesFor, whereOf } from "./fields";
import { type FormProps, StartForm } from "./forms";

export const START_BLOCK = { w: 880, h: 430, whole: true };

export interface Start {
	kind: string;
	where: Where;
}

/** The start at `at`, when what it takes is said field by field. */
export function startOf(definition: Definition, at: string): Start | null {
	if (!at.startsWith("start:")) return null;
	const kinds = Object.keys(definition.trigger ?? {});
	const kind = kinds[Number(at.slice(6))] ?? kinds[0];
	if (kind !== "http" && kind !== "mcp") return null;
	const trigger = definition.trigger[kind];
	return { kind, where: whereOf(kind, isRecord(trigger) ? trigger : {}) };
}

interface Props extends FormProps {
	start: Start;
	/** The body or the query of the last call. */
	brought: unknown;
}

/** What starts the workflow, with the fields it asks for. */
export function StartBlock({ start, brought, ...p }: Props) {
	const { kind, where } = start;
	const schema = (p.definition.trigger[kind] as Written | undefined)?.[where];
	const fields = fieldsIn(schema);
	const [fresh, setFresh] = useState("");
	const add = (path: string[]) => {
		const next = addField(p.definition, { kind, where, path });
		setFresh([...path, "+"].join("."));
		p.onChange(next);
	};
	const bring = isRecord(brought) && Object.keys(brought).some((name) => !fields?.some((field) => field.name === name)) ? () => p.onChange(bringFields(p.definition, start, brought)) : undefined;
	const act = (first: boolean) => (
		<div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
			<Button variant={first ? "primary" : "secondary"} icon="plus" onClick={() => add([])}>
				{t("Campo")}
			</Button>
			{bring && (
				<Button icon="clock" onClick={bring}>
					{t("Tirar da última chamada")}
				</Button>
			)}
		</div>
	);
	let main: ReactNode;
	if (!fields) {
		const file = isRecord(schema) && typeof schema.$ref === "string" ? schema.$ref : null;
		main = (
			<div className="well start-none">
				<Icon name="code" size={28} />
				<span className="m cut">{file ?? t("Escrito no código")}</span>
			</div>
		);
	} else if (!fields.length) {
		main = (
			<div className="well start-none">
				<span style={{ fontSize: 16, lineHeight: "20px", fontWeight: 500, color: "var(--t1)" }}>{t("O que vem no pedido?")}</span>
				{act(true)}
			</div>
		);
	} else {
		main = (
			<>
				<div className="field-row field-head">
					<span>{t("Campo")}</span>
					<span>{t("Tipo")}</span>
					<span style={{ textAlign: "center" }}>{t("Obrigatório")}</span>
					<span />
				</div>
				<div className="field-rows scr" data-scroll>
					<Rows fields={fields} edit={{ ...start, path: [] }} definition={p.definition} fresh={fresh} onAdd={add} onChange={p.onChange} />
				</div>
				{act(false)}
			</>
		);
	}
	return (
		<div className="open-two">
			<div className="main">{main}</div>
			<div className="form">
				<StartForm {...p} />
			</div>
		</div>
	);
}

interface RowsProps extends Pick<Props, "definition" | "onChange"> {
	fields: Field[];
	edit: FieldEdit;
	/** Where the last one was added: it takes the cursor. */
	fresh: string;
	onAdd: (path: string[]) => void;
}

function Rows(p: RowsProps) {
	const { edit, definition } = p;
	const mine = p.fresh === [...edit.path, "+"].join(".");
	return p.fields.map((field, index) => {
		const path = [...edit.path, field.name];
		const key = path.join(".");
		return (
			// biome-ignore lint/suspicious/noArrayIndexKey: a field keeps its row while its name changes
			<div key={index} className="field-one" style={{ paddingLeft: edit.path.length ? 22 : 0 }}>
				<div className="field-row">
					<Name name={field.name} taken={p.fields.map((one) => one.name)} fresh={mine && index === p.fields.length - 1 && field.name.replace(/\d*$/, "") === t("campo")} onName={(name) => p.onChange(renameField(definition, edit, field.name, name))} />
					<TypeSelect field={field} where={edit.where} onType={(type) => type !== field.type && p.onChange(typeField(definition, edit, field.name, type))} />
					<span style={{ display: "flex", justifyContent: "center" }}>
						<Switch label={t("Obrigatório: {key}", { key })} checked={field.needed} onChange={(on) => p.onChange(needField(definition, edit, field.name, on))} />
					</span>
					<Button compact icon="x" label={t("Tirar {name}", { name: key })} onClick={() => p.onChange(removeField(definition, edit, field.name))} />
				</div>
				{field.options && <Options key={key} options={field.options} label={t("Opções de {key}", { key })} onText={(text) => p.onChange(optionsField(definition, edit, field.name, text), `options ${key}`)} />}
				{field.fields && (
					<>
						<Rows {...p} fields={field.fields} edit={{ ...edit, path }} />
						<div style={{ paddingLeft: 22 }}>
							<Button compact icon="plus" onClick={() => p.onAdd(path)}>
								{t("Campo em {name}", { name: field.name })}
							</Button>
						</div>
					</>
				)}
			</div>
		);
	});
}

/** The name changes when the person leaves it: half a name is nobody's. */
function Name({ name, taken, fresh, onName }: { name: string; taken: string[]; fresh: boolean; onName: (name: string) => void }) {
	const [text, setText] = useState<string | null>(null);
	const wrong = text !== null && text !== name && (!text.trim() || taken.includes(text.trim()));
	const keep = () => {
		if (text !== null && !wrong && text.trim() !== name) onName(text.trim());
		setText(null);
	};
	return (
		<input
			className="in m"
			aria-label={t("Nome do campo")}
			aria-invalid={wrong || undefined}
			value={text ?? name}
			// biome-ignore lint/a11y/noAutofocus: the person just asked for this field
			autoFocus={fresh}
			onFocus={(event) => fresh && event.currentTarget.select()}
			onChange={(event) => setText(event.target.value)}
			onBlur={keep}
			onKeyDown={(event) => {
				if (event.key === "Enter") event.currentTarget.blur();
				if (event.key === "Escape") setText(null);
			}}
		/>
	);
}

function TypeSelect({ field, where, onType }: { field: Field; where: Where; onType: (type: string) => void }) {
	const [at, setAt] = useState<Place | null>(null);
	const types = typesFor(where);
	const text = types.find(({ value }) => value === field.type)?.text ?? t("Outro");
	return (
		<>
			<button type="button" className="in field-type" aria-haspopup="menu" aria-expanded={!!at} aria-label={t("Tipo de {name}: {text}", { name: field.name, text })} onClick={(event) => setAt(below(event.currentTarget, 168))}>
				<span className="cut">{text}</span>
				<Icon name="down" size={14} />
			</button>
			{at && (
				<Popover label={t("Tipo")} at={at} width={168} onClose={() => setAt(null)}>
					{types.map(({ value, text }) => (
						<MenuItem
							key={value}
							selected={value === field.type}
							onClick={() => {
								onType(value);
								setAt(null);
							}}
						>
							{text}
						</MenuItem>
					))}
				</Popover>
			)}
		</>
	);
}

function Options({ options, label, onText }: { options: unknown[]; label: string; onText: (text: string) => void }) {
	const [text, setText] = useState(() => options.join(", "));
	return (
		<input
			className="in m field-options"
			aria-label={label}
			aria-invalid={!options.length || undefined}
			placeholder={t("novo, pago, enviado")}
			value={text}
			onChange={(event) => {
				setText(event.target.value);
				onText(event.target.value);
			}}
		/>
	);
}
