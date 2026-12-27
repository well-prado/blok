import { useState } from "react";
import { Button, Dialog, Input } from "@/ds";
import { type Asked, useWrite } from "./api";
import { NAME, exampleOf, labelOf, troubleOf } from "./words";

interface Props {
	title: string;
	/** The connection's name, or the one proposed for a new one. */
	name: string;
	isNew?: boolean;
	taken?: string[];
	asks: Asked[];
	/** The field to start at. */
	at?: string;
	onClose: () => void;
	onDone: (name: string) => void;
}

/** Writes a connection's fields. What it already holds never comes here: a field left empty stays as it is. */
export function ConnectionForm(p: Props) {
	const write = useWrite();
	const [name, setName] = useState(p.name);
	const [values, setValues] = useState<Record<string, string>>({});
	const [dropped, setDropped] = useState<string[]>([]);
	const [own, setOwn] = useState<{ name: string; value: string }[]>(p.asks.length ? [] : [{ name: "", value: "" }]);
	const rest = p.asks.filter((ask) => ask.optional && !ask.given && ask.name !== p.at);
	const [more, setMore] = useState(rest.length === p.asks.length);
	const shown = p.asks.filter((ask) => more || !rest.includes(ask));

	const typed = own.filter((one) => one.name.trim() && one.value);
	const fields = Object.fromEntries([...Object.entries(values).filter(([, value]) => value), ...typed.map((one) => [one.name.trim(), one.value])]);
	const keep = p.asks.filter((ask) => ask.given && !fields[ask.name] && !dropped.includes(ask.name)).map((ask) => ask.name);
	const wrongName = !p.isNew ? undefined : p.taken?.includes(name) ? "Já existe uma com este nome" : name && !NAME.test(name) ? "Use letras minúsculas, números e hífens" : undefined;
	const ready = Object.keys(fields).length > 0 && !!name && !wrongName && !write.isPending;
	const setOne = (index: number, next: Partial<{ name: string; value: string }>) => setOwn(own.map((one, at) => (at === index ? { ...one, ...next } : one)));

	return (
		<Dialog
			title={p.title}
			onClose={p.onClose}
			onSubmit={() => ready && write.mutate({ name, fields, keep }, { onSuccess: () => p.onDone(name) })}
			actions={
				<>
					<Button onClick={p.onClose}>Cancelar</Button>
					<Button submit variant="primary" disabled={!ready}>
						{p.isNew ? "Conectar" : "Guardar"}
					</Button>
				</>
			}
		>
			<div className="cn-form">
				{p.isNew && <Input label="Nome" value={name} onChange={setName} error={wrongName} />}
				{shown.map((ask) => (
					<div key={ask.name} className="cn-field" title={ask.about ?? undefined}>
						<Input
							label={labelOf(ask.name)}
							type={ask.secret ? "password" : "text"}
							value={values[ask.name] ?? ""}
							onChange={(value) => setValues({ ...values, [ask.name]: value })}
							placeholder={dropped.includes(ask.name) ? "sai ao guardar" : ask.given ? "guardado" : exampleOf(ask)}
							autoFocus={ask.name === p.at}
						/>
						{ask.given && ask.optional && !values[ask.name] && (
							<Button
								icon={dropped.includes(ask.name) ? "undo" : "trash"}
								label={`${dropped.includes(ask.name) ? "Manter" : "Tirar"} ${labelOf(ask.name)}`}
								onClick={() => setDropped(dropped.includes(ask.name) ? dropped.filter((one) => one !== ask.name) : [...dropped, ask.name])}
							/>
						)}
					</div>
				))}
				{own.map((one, index) => (
					// biome-ignore lint/suspicious/noArrayIndexKey: a row is its place
					<div key={index} className="cn-own">
						<Input label="Campo" value={one.name} onChange={(next) => setOne(index, { name: next })} placeholder="apiKey" />
						<Input label="Valor" type="password" value={one.value} onChange={(value) => setOne(index, { value })} />
					</div>
				))}
				<div className="bar">
					{!more && rest.length > 0 && (
						<Button compact icon="down" onClick={() => setMore(true)}>
							Mais campos
						</Button>
					)}
					{(more || !rest.length) && (
						<Button compact icon="plus" onClick={() => setOwn([...own, { name: "", value: "" }])}>
							Outro campo
						</Button>
					)}
				</div>
				{write.error && (
					<p role="alert" className="err">
						{troubleOf(write.error)}
					</p>
				)}
			</div>
		</Dialog>
	);
}
