import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { ApiError, v1 } from "@/api/client";
import { applyPlan, makePlan } from "@/api/plans";
import { Button, Dialog, Input, KeyValue, Mono, Status } from "@/ds";
import { t } from "@/lib/lang";
import { useSay } from "@/shell/Toasts";
import { type AccountOf, backTo, connectionAt } from "./api";
import { NAME, labelOf, troubleOf } from "./words";

interface Props {
	title: string;
	/** The catalog connector people sign in to. */
	connector: string;
	account: AccountOf;
	name: string;
	taken: string[];
	/** For somebody who has a key of the service instead. */
	onKey: () => void;
	onClose: () => void;
}

const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));

/** Where to sign in. The app reads blok.json again a moment after the account is written there. */
async function signIn(name: string): Promise<string | null> {
	for (let tries = 0; ; tries++) {
		try {
			return (await v1<{ url: string | null }>(`${connectionAt(name)}/connect`, { method: "POST", body: { returnTo: backTo(name) } })).url;
		} catch (error) {
			const early = error instanceof ApiError && [0, 404, 503].includes(error.status);
			if (!early || tries >= 30) throw error;
			await wait(300);
		}
	}
}

/** Declares an account of a service and goes to its sign-in. The app's own id at the service is asked once. */
export function AccountForm({ title, connector, account, taken, onKey, onClose, ...p }: Props) {
	const cache = useQueryClient();
	const say = useSay();
	const [name, setName] = useState(p.name);
	const [values, setValues] = useState<Record<string, string>>({});
	const known = taken.includes(account.client);
	const address = `${location.origin}/.well-known/blok/oauth/callback`;
	const enter = useMutation<string | null, ApiError>({
		mutationFn: async () => {
			if (!known) await v1(connectionAt(account.client), { method: "PUT", body: { fields: Object.fromEntries(Object.entries(values).filter(([, value]) => value)), keep: [] } });
			const { id } = await makePlan({ do: "addAccount", name, connector, client: account.client });
			await applyPlan(id);
			return signIn(name);
		},
		onSuccess: (url) => (url ? location.assign(url) : onClose()),
		onSettled: () => cache.invalidateQueries({ queryKey: ["connections"] }),
	});
	const wrongName = taken.includes(name) ? t("Já existe uma com este nome") : name && !NAME.test(name) ? t("Use letras minúsculas, números e hífens") : undefined;
	const ready = !!name && !wrongName && (known || account.fields.every((field) => field.optional || values[field.name])) && !enter.isPending;
	const copy = () =>
		navigator.clipboard.writeText(address).then(
			() => say({ text: t("Endereço copiado") }),
			() => say({ text: t("O navegador não deixou copiar"), color: "red" }),
		);
	return (
		<Dialog
			title={title}
			onClose={onClose}
			onSubmit={() => ready && enter.mutate()}
			actions={
				<>
					<Button onClick={onKey}>{t("Usar uma chave")}</Button>
					<span style={{ flex: 1 }} />
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button submit variant="primary" disabled={!ready}>
						{enter.isPending ? t("Abrindo") : t("Entrar")}
					</Button>
				</>
			}
		>
			<div className="cn-form">
				<Input label={t("Nome")} value={name} onChange={setName} error={wrongName} />
				{known ? (
					<KeyValue label={account.client}>
						<Status look="ok">{t("Guardada")}</Status>
					</KeyValue>
				) : (
					<>
						<div className="lab">
							{t("Endereço de volta")}
							<div className="cn-back">
								<Mono>{address}</Mono>
								<Button compact icon="copy" label={t("Copiar o endereço de volta")} onClick={copy} />
							</div>
						</div>
						{account.fields.map((field) => (
							<Input
								key={field.name}
								label={labelOf(field.name)}
								type={field.name === "clientSecret" ? "password" : "text"}
								value={values[field.name] ?? ""}
								placeholder={field.optional ? t("opcional") : undefined}
								onChange={(value) => setValues({ ...values, [field.name]: value })}
							/>
						))}
					</>
				)}
				{enter.error && (
					<p role="alert" className="err">
						{troubleOf(enter.error)}
					</p>
				)}
			</div>
		</Dialog>
	);
}
