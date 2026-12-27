import { useNavigate } from "@tanstack/react-router";
import { type ReactNode, useState } from "react";
import { useAbout, useCan } from "@/api/hooks";
import type { Applied } from "@/api/plans";
import { KeyRow } from "@/ask/KeyRow";
import { Button, Dialog, Input, KeyValue, Mono, Panel, Select, Skeleton, Status, Switch, Tabs } from "@/ds";
import { useDoor } from "@/find/Doors";
import { count } from "@/lib/format";
import { type ThemeChoice, useMotion, useTheme } from "@/lib/looks";
import { Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { Places } from "./Places";
import { UpgradeDialog } from "./UpgradeDialog";
import { type Setting, type Settings, useDeletable, useDeleteRuns, useSet, useSettings, useUnset } from "./api";
import { namesOf, valueOf } from "./words";

export interface SettingsSearch {
	/** The dialog that moves the project to a newer BLOK, open. */
	upgrade?: boolean;
}

const RUNS = [
	{ key: "retention.age", text: "Guardar execuções por" },
	{ key: "observability.keepValues", text: "Guardar os dados dos blocos" },
	{ key: "defaults.timeout", text: "Tempo limite" },
];
const SECRETS = [
	{ key: "redact", text: "Esconder dos registros" },
	{ key: "neverStore", text: "Nunca guardar" },
	{ key: "env", text: "Variáveis que os workflows leem" },
];
const BASE = { sqlite: "SQLite", postgres: "Postgres", memory: "Só na memória" };

export function SettingsPage({ search }: { search: SettingsSearch }) {
	const told = useSettings();
	const can = useCan();
	/** The project's own settings are in the panel around. */
	const inPanel = !!useAbout().data?.ticketsFrom;
	const go = useNavigate();
	const [changing, setChanging] = useState<{ setting: Setting; text: string } | null>(null);
	const [deleting, setDeleting] = useState(false);
	const say = useSay();
	const undo = useUnset();
	const all = told.data;
	/** Here and not in the dialog, which is gone by the time somebody takes it back. */
	const changed = ({ id, restart }: Applied, setting: Setting) => {
		setChanging(null);
		say({
			text: restart?.length ? "Vale quando o app reiniciar" : setting.counts === "published" ? "Vale no app publicado" : "Guardado",
			color: restart?.length ? "amber" : "green",
			action: (
				<Button
					compact
					variant="secondary"
					icon="undo"
					onClick={() => undo.mutate(id, { onSuccess: () => say({ text: "Voltou como estava" }), onError: (error) => say({ text: error.message, color: "red" }) })}
				>
					Desfazer
				</Button>
			),
		});
	};
	const row = ({ key, text }: { key: string; text: string }) => {
		const setting = all?.settings.find((one) => one.key === key);
		if (!setting) return null;
		return (
			<KeyValue key={key} label={text}>
				<span className="st-row">
					<span className="m" title={valueOf(setting)}>
						{valueOf(setting)}
					</span>
					{setting.editable && can.build && (
						<Button compact variant="secondary" label={`Mudar ${text.toLowerCase()}`} onClick={() => setChanging({ setting, text })}>
							Mudar
						</Button>
					)}
				</span>
			</KeyValue>
		);
	};
	const upgrade = (open: boolean) => go({ to: "/settings", search: open ? { upgrade: true } : {}, replace: !open });
	return (
		<Places at="/settings">
			{inPanel ? null : told.isError && !all ? (
				<Trouble error={told.error} retry={told.refetch} />
			) : !all ? (
				[220, 180, 180].map((height, index) => <Skeleton key={`${height} ${index}`} width="100%" height={height} radius={20} />)
			) : (
				<>
					<Panel title="App">
						<App all={all} upgrade={can.build ? () => upgrade(true) : undefined} />
					</Panel>
					<Panel title="Execuções">
						{RUNS.map(row)}
						<KeyValue label="Diário cifrado">
							<Status look={all.journalSealed ? "ok" : "off"}>{all.journalSealed ? "Sim" : "Não"}</Status>
						</KeyValue>
					</Panel>
					<Panel title="Segredos">{SECRETS.map(row)}</Panel>
				</>
			)}
			<Studio edits={!!can.build} />
			{can.build && !!all && (
				<Panel>
					<KeyValue label="Apagar todas as execuções">
						<Button compact variant="danger" icon="trash" onClick={() => setDeleting(true)}>
							Apagar
						</Button>
					</KeyValue>
				</Panel>
			)}
			{changing && <Change {...changing} onClose={() => setChanging(null)} onDone={(applied) => changed(applied, changing.setting)} />}
			{deleting && <DeleteAll onClose={() => setDeleting(false)} />}
			{search.upgrade && all && can.build && <UpgradeDialog from={all.blok.project ?? all.blok.running} onClose={() => upgrade(false)} />}
		</Places>
	);
}

function App({ all, upgrade }: { all: Settings; upgrade?: () => void }) {
	return (
		<>
			<KeyValue label="Nome">
				<Mono>{all.app.name}</Mono>
			</KeyValue>
			<KeyValue label="BLOK">
				<Mono>{all.blok.project ?? all.blok.running}</Mono>
				{all.blok.newest && upgrade && (
					<Button compact variant="secondary" icon="up" onClick={upgrade}>
						{`Atualizar para ${all.blok.newest}`}
					</Button>
				)}
			</KeyValue>
			<KeyValue label="Banco">
				<Status look={all.database === "memory" ? "off" : "ok"}>{BASE[all.database]}</Status>
			</KeyValue>
			<KeyValue label="Filas e agenda">
				<Status look={all.workers ? "ok" : "off"}>{all.workers ? "Rodam aqui" : "Não rodam aqui"}</Status>
			</KeyValue>
			{all.restart.length > 0 && (
				<KeyValue label="Espera o app reiniciar">
					<Mono color="atxt">{all.restart.join(", ")}</Mono>
				</KeyValue>
			)}
		</>
	);
}

const THEMES: { value: ThemeChoice; text: string }[] = [
	{ value: "dark", text: "Escuro" },
	{ value: "light", text: "Claro" },
	{ value: "system", text: "Do sistema" },
];

/** What this browser remembers, and the AI account of who writes here. */
function Studio({ edits }: { edits: boolean }) {
	const [, setTheme, theme] = useTheme();
	const [motion, setMotion] = useMotion();
	const door = useDoor();
	return (
		<Panel title="Studio">
			<KeyValue label="Tema">
				<Tabs compact label="Tema" items={THEMES} value={theme} onChange={setTheme} />
			</KeyValue>
			<KeyValue label="Animações">
				<Switch label="Animações" checked={motion} onChange={setMotion} />
			</KeyValue>
			<KeyValue label="Atalhos">
				<Button compact variant="secondary" onClick={() => door("keys")}>
					Ver
				</Button>
			</KeyValue>
			{edits && <KeyRow />}
		</Panel>
	);
}

const KEEP = ["all", "failures", "none"];
const AGES = ["1d", "7d", "30d", "90d", "365d", "off"];

function Change({ setting, text, onClose, onDone }: { setting: Setting; text: string; onClose: () => void; onDone: (applied: Applied) => void }) {
	const { key, value } = setting;
	const list = Array.isArray(value);
	const now = list ? value.join(", ") : value == null ? "" : typeof value === "string" ? value : JSON.stringify(value);
	const [draft, setDraft] = useState(now);
	const set = useSet();
	const choices = key === "retention.age" ? AGES : key === "observability.keepValues" ? KEEP : null;
	const options = choices && [...new Set([...choices, now])].filter(Boolean);
	const next = list ? namesOf(draft) : draft.trim() || null;
	const save = () => set.mutate({ [key]: next }, { onSuccess: onDone });
	return (
		<Dialog
			title={text}
			onClose={onClose}
			onSubmit={() => !set.isPending && draft !== now && save()}
			actions={
				<>
					<Button onClick={onClose}>Cancelar</Button>
					<Button submit variant="primary" disabled={draft === now || set.isPending}>
						Guardar
					</Button>
				</>
			}
		>
			<div className="st-form">
				{options ? (
					<Select label={text} value={draft} options={options.map((one) => ({ value: one, text: valueOf({ key, value: one }) }))} onChange={setDraft} />
				) : (
					<Input label={list ? "Nomes" : "Tempo"} multiline={list} value={draft} onChange={setDraft} placeholder={list ? "cpf, telefone" : "10m"} />
				)}
				{set.error && (
					<p role="alert" className="err">
						{set.error.code === "invalid_settings" ? "O BLOK não aceita este valor" : set.error.message}
					</p>
				)}
			</div>
		</Dialog>
	);
}

/** The word a person writes, so that a click alone never deletes everything. */
const WORD = "apagar";

function DeleteAll({ onClose }: { onClose: () => void }) {
	const [at] = useState(Date.now);
	const [word, setWord] = useState("");
	const { data, isError } = useDeletable(at);
	const remove = useDeleteRuns(at);
	const say = useSay();
	const ready = word.trim().toLowerCase() === WORD && !!data?.wouldDelete && !remove.isPending;
	const send = () =>
		remove.mutate(undefined, {
			onSuccess: ({ deleted, kept }) => {
				const left = Object.values(kept).reduce((sum, one) => sum + one, 0);
				say({ text: `${plural(deleted, "execução apagada", "execuções apagadas")}${left ? `, ${plural(left, "ficou", "ficaram")}` : ""}`, color: left ? "amber" : "green" });
				onClose();
			},
		});
	const title = isError ? "Apagar execuções" : !data ? "Contando" : data.wouldDelete ? `Apagar ${plural(data.wouldDelete, "execução", "execuções")}?` : "Nada para apagar";
	return (
		<Dialog
			title={title}
			onClose={onClose}
			onSubmit={() => ready && send()}
			actions={
				<>
					<Button onClick={onClose}>Cancelar</Button>
					<Button submit variant="danger" disabled={!ready}>
						Apagar
					</Button>
				</>
			}
		>
			<div className="st-form">
				<p className="st-note">
					Não dá para desfazer.{data?.open ? ` ${plural(data.open, "em andamento fica", "em andamento ficam")}.` : ""}
				</p>
				<Input label={`Escreva ${WORD}`} value={word} onChange={setWord} />
				{remove.error && (
					<p role="alert" className="err">
						{remove.error.message}
					</p>
				)}
			</div>
		</Dialog>
	);
}

const plural = (many: number, one: string, more: string): ReactNode & string => `${count(many)} ${many === 1 ? one : more}`;
