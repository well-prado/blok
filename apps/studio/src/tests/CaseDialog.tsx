import { useMutation } from "@tanstack/react-query";
import { useState } from "react";
import type { ApiError } from "@/api/client";
import type { RunDetail } from "@/api/types";
import { Button, Dialog, Input, Select } from "@/ds";
import { REDACTED } from "@/lib/format";
import { type NewCase, addCase } from "./api";


function places(value: unknown, at = ""): string[] {
	if (value === REDACTED) return [at];
	if (typeof value !== "object" || value === null) return [];
	return Object.entries(value).flatMap(([key, inside]) => places(inside, `${at}/${key.replaceAll("~", "~0").replaceAll("/", "~1")}`));
}

interface Request {
	body?: unknown;
	params?: Record<string, unknown>;
	query?: Record<string, unknown>;
}

/** A case is a request and the status it should get. The last real request is a good first one. */
export function CaseDialog({ workflow, last, signsIn, taken, onClose, onDone }: { workflow: string; last: RunDetail | null; signsIn: boolean; taken: string[]; onClose: () => void; onDone: (name: string) => void }) {
	const real = last?.run.input.kept ? (last.run.input.value as Request | null) : null;
	const [from, setFrom] = useState(real ? "last" : "own");
	const [name, setName] = useState("");
	const first = JSON.stringify(real?.body ?? {}, null, 2);
	const [body, setBody] = useState(first);
	const [status, setStatus] = useState(last?.run.status === "completed" || !last ? "200" : "");
	const [who, setWho] = useState(last?.run.subject ?? "");
	const [error, setError] = useState<{ on: "name" | "body" | "status" | "who"; text: string }>();
	const add = useMutation<unknown, ApiError, NewCase>({
		mutationFn: addCase,
		onSuccess: (_, made) => onDone(made.name),
		onError: (failure) => {
			if (failure.code === "case_exists") return setError({ on: "name", text: "Já existe um com esse nome" });
			if (failure.code === "needs_auth") return setError({ on: "who", text: "Escreva quem entrou" });
			setError({ on: "body", text: failure.message });
		},
	});
	const save = () => {
		const named = name.trim();
		if (!named) return setError({ on: "name", text: "Escreva um nome" });
		if (taken.includes(named)) return setError({ on: "name", text: "Já existe um com esse nome" });
		if (status && !/^[1-5]\d\d$/.test(status)) return setError({ on: "status", text: "De 100 a 599" });
		if (signsIn && !who.trim()) return setError({ on: "who", text: "Escreva quem entrou" });
		const made: NewCase = { workflow, name: named, auth: who.trim() || undefined, expect: status ? { status: Number(status) } : undefined };
		if (from === "last" && body === first && last) return add.mutate({ ...made, run: last.run.id });
		let value: unknown;
		try {
			value = body.trim() ? JSON.parse(body) : undefined;
		} catch {
			return setError({ on: "body", text: "Não é um JSON" });
		}
		if (places(value).length) return setError({ on: "body", text: "Troque [REDACTED] por um valor inventado" });
		add.mutate({ ...made, request: { body: value, params: real?.params, query: real?.query } });
	};
	const on = (field: "name" | "body" | "status" | "who") => (error?.on === field ? error.text : undefined);
	const typed = (set: (text: string) => void) => (text: string) => {
		set(text);
		setError(undefined);
	};
	return (
		<Dialog
			title="Novo teste"
			onClose={onClose}
			onSubmit={save}
			actions={
				<>
					<Button onClick={onClose}>Cancelar</Button>
					<Button submit variant="primary" disabled={add.isPending}>
						Criar
					</Button>
				</>
			}
		>
			<div style={{ display: "grid", gap: 14 }}>
				<Input label="Nome" mono={false} value={name} onChange={typed(setName)} placeholder="Cliente novo" error={on("name")} autoFocus />
				{real && (
					<Select
						label="Pedido"
						value={from}
						options={[
							{ value: "last", text: "O último" },
							{ value: "own", text: "Vazio" },
						]}
						onChange={(value) => {
							setFrom(value);
							setBody(value === "last" ? first : "{}");
							setError(undefined);
						}}
					/>
				)}
				<Input label="Corpo" multiline value={body} onChange={typed(setBody)} error={on("body")} />
				<div style={{ display: "grid", gridTemplateColumns: signsIn ? "1fr 1fr" : "1fr", gap: 14 }}>
					<Input label="Resposta esperada" value={status} onChange={typed(setStatus)} placeholder="200" error={on("status")} />
					{signsIn && <Input label="Quem entrou" value={who} onChange={typed(setWho)} placeholder="ana" error={on("who")} />}
				</div>
			</div>
		</Dialog>
	);
}
