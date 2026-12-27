import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { type ApiError, v1 } from "@/api/client";
import { useAbout, useCan } from "@/api/hooks";
import { Button, Dialog, Empty, Input, Mono, Panel, Select, Skeleton, Status, Table, Tick } from "@/ds";
import { useNow } from "@/lib/clock";
import { ago, left } from "@/lib/format";
import { t } from "@/lib/lang";
import { Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { Places } from "./Places";
import { PERMISSIONS, type Permission, canOf } from "./acts";

export interface StudioKey {
	id: string;
	name: string;
	can: Permission[];
	createdBy: string | null;
	expiresAtMs: number | null;
	lastUsedAtMs: number | null;
	state: "active" | "expired" | "cancelled";
}

export const useKeys = () => useQuery({ queryKey: ["studio-keys"], queryFn: async () => (await v1<{ keys: StudioKey[] }>("/keys")).keys, refetchInterval: 15_000 });

const COLUMNS = [
	{ name: t("Nome"), width: "minmax(150px, 1fr)" },
	{ name: t("Pode"), width: "minmax(190px, 1.4fr)" },
	{ name: t("Usada"), width: "100px" },
	{ name: t("Vence"), width: "100px" },
	{ name: "", width: "110px", align: "right" as const },
];
const LIVES = [
	{ value: "7d", text: t("7 dias") },
	{ value: "30d", text: t("30 dias") },
	{ value: "90d", text: t("90 dias") },
	{ value: "365d", text: t("1 ano") },
	{ value: "never", text: t("Para sempre") },
];
const LOOK = { active: "ok", expired: "off", cancelled: "off" } as const;

/** Who gets in, for the Studio of a server. */
export function KeysPage() {
	const keys = useKeys();
	const own = useAbout().data?.who?.keyId;
	const now = useNow(30_000);
	const [making, setMaking] = useState(false);
	const [ending, setEnding] = useState<StudioKey | null>(null);
	const rows = (keys.data ?? []).toSorted((a, b) => Number(b.state === "active") - Number(a.state === "active") || a.name.localeCompare(b.name));
	const make = (
		<Button variant="primary" icon="plus" onClick={() => setMaking(true)}>
			{t("Nova chave")}
		</Button>
	);
	return (
		<Places at="/settings/keys" action={rows.length > 0 && <span className="st-new">{make}</span>}>
			{keys.isError && !keys.data ? (
				<Trouble error={keys.error} retry={keys.refetch} />
			) : keys.isPending ? (
				<Skeleton width="100%" height={260} radius={20} />
			) : rows.length === 0 ? (
				<div className="page-mid">
					<Empty title={t("Nenhuma chave")} action={make} />
				</div>
			) : (
				<Panel>
					<Table
						label={t("Chaves")}
						columns={COLUMNS}
						minWidth={720}
						rows={rows.map((one) => ({
							key: one.id,
							cells: [
								<Status key="name" look={LOOK[one.state]}>
									{one.name}
								</Status>,
								<span key="can" style={{ color: "var(--t2)" }}>
									{canOf(one.can)}
								</span>,
								<Mono key="used" color="t2">
									{one.lastUsedAtMs == null ? t("nunca") : ago(one.lastUsedAtMs, now)}
								</Mono>,
								<Mono key="ends" color={one.state === "active" ? "t2" : "t3"}>
									{one.state === "cancelled" ? t("cancelada") : one.state === "expired" ? t("vencida") : one.expiresAtMs == null ? t("nunca") : left(one.expiresAtMs - now)}
								</Mono>,
								one.state === "active" && (
									<Button key="end" compact variant="danger" label={t("Cancelar {name}", { name: one.name })} onClick={() => setEnding(one)}>
										{t("Cancelar")}
									</Button>
								),
							],
						}))}
					/>
				</Panel>
			)}
			{making && <NewKey onClose={() => setMaking(false)} />}
			{ending && <EndKey one={ending} own={ending.id === own} onClose={() => setEnding(null)} />}
		</Places>
	);
}

function NewKey({ onClose }: { onClose: () => void }) {
	const cache = useQueryClient();
	const say = useSay();
	const [name, setName] = useState("");
	// Who makes keys has every other permission, and gives this one only if they have it.
	const own = useCan();
	const [can, setCan] = useState<Permission[]>(["see"]);
	const [expires, setExpires] = useState("90d");
	const make = useMutation<{ secret: string }, ApiError>({
		mutationFn: () => v1("/keys", { method: "POST", body: { name: name.trim(), can, expires } }),
		onSuccess: () => cache.invalidateQueries({ queryKey: ["studio-keys"] }),
	});
	if (make.data) {
		const { secret } = make.data;
		const copy = () =>
			navigator.clipboard.writeText(secret).then(
				() => say({ text: t("Chave copiada") }),
				() => say({ text: t("O navegador não deixou copiar"), color: "red" }),
			);
		return (
			<Dialog
				title={t("Chave de {name}", { name: name.trim() })}
				width={560}
				onClose={onClose}
				actions={
					<Button variant="primary" onClick={onClose}>
						{t("Já guardei")}
					</Button>
				}
			>
				<div className="st-form">
					<div className="st-command">
						<Mono>{secret}</Mono>
						<Button compact icon="copy" label={t("Copiar a chave")} onClick={copy} />
					</div>
					<Status look="wait">{t("Ela só aparece agora")}</Status>
				</div>
			</Dialog>
		);
	}
	const ready = !!name.trim() && !make.isPending;
	return (
		<Dialog
			title={t("Nova chave")}
			onClose={onClose}
			onSubmit={() => ready && make.mutate()}
			actions={
				<>
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button submit variant="primary" disabled={!ready}>
						{t("Criar")}
					</Button>
				</>
			}
		>
			<div className="st-form">
				<Input label={t("Nome de quem vai usar")} value={name} onChange={setName} />
				<fieldset className="st-can">
					<legend>{t("Pode")}</legend>
					{PERMISSIONS.filter((one) => one.value !== "seeTables" || own.seeTables).map(({ value, text }) => (
						<label key={value}>
							{value === "see" ? (
								<Tick checked label={text} onChange={() => {}} />
							) : (
								<Tick checked={can.includes(value)} label={text} onChange={(on) => setCan(on ? [...can, value] : can.filter((one) => one !== value))} />
							)}
							{text}
						</label>
					))}
				</fieldset>
				<Select label={t("Vale por")} value={expires} options={LIVES} onChange={setExpires} />
				{make.error && (
					<p role="alert" className="err">
						{make.error.status === 0 ? t("O app não respondeu") : make.error.message}
					</p>
				)}
			</div>
		</Dialog>
	);
}

function EndKey({ one, own, onClose }: { one: StudioKey; own: boolean; onClose: () => void }) {
	const cache = useQueryClient();
	const end = useMutation<unknown, ApiError>({
		mutationFn: () => v1(`/keys/${encodeURIComponent(one.id)}`, { method: "DELETE" }),
		onSuccess: async () => {
			onClose();
			await cache.invalidateQueries({ queryKey: ["studio-keys"] });
		},
	});
	return (
		<Dialog
			title={t("Cancelar a chave de {name}?", { name: one.name })}
			onClose={onClose}
			actions={
				<>
					<Button onClick={onClose}>{t("Voltar")}</Button>
					<Button variant="danger" disabled={end.isPending} onClick={() => end.mutate()}>
						{t("Cancelar a chave")}
					</Button>
				</>
			}
		>
			<p className="st-note">{own ? t("É a sua chave. Você sai agora.") : t("Quem entrou com ela sai agora.")}</p>
			{end.error && (
				<p role="alert" className="err">
					{end.error.status === 0 ? t("O app não respondeu") : end.error.message}
				</p>
			)}
		</Dialog>
	);
}
