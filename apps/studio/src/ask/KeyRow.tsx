import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Button, Dialog, Input, KeyValue, Select } from "@/ds";
import { type Account, type Provider, accountQuery, useKeepAccount } from "./api";
import { wrongAccount } from "./words";

const PROVIDERS: { value: Provider; text: string }[] = [
	{ value: "anthropic", text: "Claude" },
	{ value: "openai", text: "OpenAI ou compatível" },
];

/** The person's own AI account, in the settings. Without one nobody sees where to ask. */
export function KeyRow() {
	const account = useQuery(accountQuery()).data;
	const [open, setOpen] = useState(false);
	if (!account) return null;
	return (
		<KeyValue label="IA para pedir em palavras">
			<span className="st-row">
				{account.set && <span className="m">{account.model}</span>}
				<Button compact variant="secondary" label={account.set ? "Mudar a chave da IA" : "Pôr a chave da IA"} onClick={() => setOpen(true)}>
					{account.set ? "Mudar" : "Pôr chave"}
				</Button>
			</span>
			{open && <KeyDialog account={account} onClose={() => setOpen(false)} />}
		</KeyValue>
	);
}

function KeyDialog({ account, onClose }: { account: Account; onClose: () => void }) {
	const [provider, setProvider] = useState<Provider>(account.set ? account.provider : "anthropic");
	const [key, setKey] = useState("");
	const [model, setModel] = useState(account.set ? account.model : "");
	const [address, setAddress] = useState((account.set && account.apiBase) || "");
	const keep = useKeepAccount();
	/** The key that is kept goes only to who it was given for. */
	const isKept = account.set && account.provider === provider && (account.apiBase ?? "") === address.trim();
	const isClaude = provider === "anthropic";
	const save = () => keep.mutate({ provider, apiKey: key.trim() || undefined, model: model.trim() || undefined, apiBase: address.trim() || undefined }, { onSuccess: onClose });
	return (
		<Dialog
			title="IA para pedir em palavras"
			onClose={onClose}
			onSubmit={() => !keep.isPending && save()}
			actions={
				<>
					{account.set && (
						<Button variant="danger" onClick={() => keep.mutate(null, { onSuccess: onClose })}>
							Esquecer
						</Button>
					)}
					<Button onClick={onClose}>Cancelar</Button>
					<Button submit variant="primary" disabled={keep.isPending}>
						Guardar
					</Button>
				</>
			}
		>
			<div className="st-form">
				<Select
					label="Conta"
					value={provider}
					options={PROVIDERS}
					onChange={(next) => {
						setProvider(next as Provider);
						setModel("");
						setAddress("");
					}}
				/>
				<Input label="Chave" type="password" value={key} onChange={setKey} placeholder={isKept ? "guardada" : isClaude ? "sk-ant-…" : "sk-…"} />
				<Input label="Modelo" value={model} onChange={setModel} placeholder={isClaude ? "claude-opus-5-6" : "nome do modelo"} />
				<Input label="Endereço" value={address} onChange={setAddress} placeholder={isClaude ? "https://api.anthropic.com" : "https://api.openai.com/v1"} />
				<p className="st-note">A chave fica só neste computador. Vão para a IA o seu pedido, o desenho sem os valores e os contratos dos blocos.</p>
				{keep.error && (
					<p role="alert" className="err">
						{keep.error.code === "invalid_ai_account" ? wrongAccount(keep.error.message) : keep.error.message}
					</p>
				)}
			</div>
		</Dialog>
	);
}
