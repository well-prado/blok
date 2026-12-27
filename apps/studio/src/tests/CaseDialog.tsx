import { useMutation } from "@tanstack/react-query";
import { useMemo, useState } from "react";
import type { ApiError } from "@/api/client";
import type { Definition, RunDetail } from "@/api/types";
import { Button, Dialog, Input, Mono, Select, Switch } from "@/ds";
import { REDACTED, brief } from "@/lib/format";
import { answerOf, expectOf } from "./answer";
import { t } from "@/lib/lang";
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
export function CaseDialog({ workflow, definition, last, signsIn, taken, onClose, onDone }: { workflow: string; definition?: Definition; last: RunDetail | null; signsIn: boolean; taken: string[]; onClose: () => void; onDone: (name: string) => void }) {
	const real = last?.run.input.kept ? (last.run.input.value as Request | null) : null;
	const [from, setFrom] = useState(real ? "last" : "own");
	const [name, setName] = useState("");
	const first = JSON.stringify(real?.body ?? {}, null, 2);
	const [body, setBody] = useState(first);
	const [status, setStatus] = useState(last?.run.status === "completed" || !last ? "200" : "");
	const answer = useMemo(() => answerOf(last, definition), [last, definition]);
	const [held, setHeld] = useState(() => new Set<string | null>(["status", ...answer.said.filter((one) => one.same !== undefined).map((one) => `.${one.name ?? ""}`)]));
	const known = from === "last" && (answer.status !== undefined || answer.said.length > 0);
	const hidden = useMemo(() => places(real?.body).length > 0, [real]);
	const [who, setWho] = useState(last?.run.subject ?? "");
	const [error, setError] = useState<{ on: "name" | "body" | "status" | "who"; text: string }>();
	const add = useMutation<unknown, ApiError, NewCase>({
		mutationFn: addCase,
		onSuccess: (_, made) => onDone(made.name),
		onError: (failure) => {
			if (failure.code === "case_exists") return setError({ on: "name", text: t("Já existe um com esse nome") });
			if (failure.code === "needs_auth") return setError({ on: "who", text: t("Escreva quem entrou") });
			setError({ on: "body", text: failure.message });
		},
	});
	const save = () => {
		const named = name.trim();
		if (!named) return setError({ on: "name", text: t("Escreva um nome") });
		if (taken.includes(named)) return setError({ on: "name", text: t("Já existe um com esse nome") });
		if (!known && status && !/^[1-5]\d\d$/.test(status)) return setError({ on: "status", text: t("De 100 a 599") });
		if (signsIn && !who.trim()) return setError({ on: "who", text: t("Escreva quem entrou") });
		const said = answer.said.filter((one) => held.has(`.${one.name ?? ""}`));
		const expect = known ? expectOf(held.has("status") ? answer.status : undefined, said) : status ? { status: Number(status) } : undefined;
		const made: NewCase = { workflow, name: named, auth: who.trim() || undefined, expect };
		if (from === "last" && body === first && last) return add.mutate({ ...made, run: last.run.id });
		let value: unknown;
		try {
			value = body.trim() ? JSON.parse(body) : undefined;
		} catch {
			return setError({ on: "body", text: t("Não é um JSON") });
		}
		if (places(value).length) return setError({ on: "body", text: t("Troque [REDACTED] por um valor inventado") });
		add.mutate({ ...made, request: { body: value, params: real?.params, query: real?.query } });
	};
	const on = (field: "name" | "body" | "status" | "who") => (error?.on === field ? error.text : undefined);
	const typed = (set: (text: string) => void) => (text: string) => {
		set(text);
		setError(undefined);
	};
	const hold = (key: string, label: string, text: string, off = false) => (
		<div key={key} className="it held">
			<Switch
				checked={held.has(key)}
				disabled={off}
				label={label}
				onChange={(next) => {
					const all = new Set(held);
					if (next) all.add(key);
					else all.delete(key);
					setHeld(all);
				}}
			/>
			<span className="m cut">{label}</span>
			<Mono color="t2">{text}</Mono>
		</div>
	);
	return (
		<Dialog
			title={known ? t("Guardar como teste") : t("Novo teste")}
			onClose={onClose}
			onSubmit={save}
			actions={
				<>
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button submit variant="primary" disabled={add.isPending}>
						{known ? t("Guardar") : t("Criar")}
					</Button>
				</>
			}
		>
			<div style={{ display: "grid", gap: 14 }}>
				<Input label={t("Nome")} mono={false} value={name} onChange={typed(setName)} placeholder={t("Cliente novo")} error={on("name")} autoFocus />
				{real && (
					<Select
						label={t("Pedido")}
						value={from}
						options={[
							{ value: "last", text: t("O último") },
							{ value: "own", text: t("Vazio") },
						]}
						onChange={(value) => {
							setFrom(value);
							setBody(value === "last" ? first : "{}");
							setError(undefined);
						}}
					/>
				)}
				{(!known || hidden || on("body")) && <Input label={t("Corpo")} multiline value={body} onChange={typed(setBody)} error={on("body")} />}
				{known && (
					<div role="group" aria-label={t("A resposta tem")}>
						<span className="held-title">{t("A resposta tem")}</span>
						<div className="held-list scr" data-scroll>
							{answer.status !== undefined && hold("status", "status", String(answer.status))}
							{answer.said.map((one) => hold(`.${one.name ?? ""}`, one.name ?? t("resposta"), one.same === undefined ? t("muda a cada vez") : brief(one.value), one.same === undefined && places(one.value).length > 0))}
						</div>
					</div>
				)}
				<div style={{ display: "grid", gridTemplateColumns: signsIn && !known ? "1fr 1fr" : "1fr", gap: 14 }}>
					{!known && <Input label={t("Resposta esperada")} value={status} onChange={typed(setStatus)} placeholder="200" error={on("status")} />}
					{signsIn && <Input label={t("Quem entrou")} value={who} onChange={typed(setWho)} placeholder="ana" error={on("who")} />}
				</div>
			</div>
		</Dialog>
	);
}
