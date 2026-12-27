import { useNavigate } from "@tanstack/react-router";
import { type ReactNode, useState } from "react";
import { useAbout, useCan } from "@/api/hooks";
import type { Applied } from "@/api/plans";
import { KeyRow } from "@/ask/KeyRow";
import { Button, Dialog, Input, KeyValue, Mono, Panel, Select, Skeleton, Status, Switch, Tabs } from "@/ds";
import { useDoor } from "@/find/Doors";
import { count } from "@/lib/format";
import { chooseLang, chosenLang, type LangChoice, t } from "@/lib/lang";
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
	{ key: "retention.age", text: t("Guardar execuções por") },
	{ key: "observability.keepValues", text: t("Guardar os dados dos blocos") },
	{ key: "defaults.timeout", text: t("Tempo limite") },
];
const SECRETS = [
	{ key: "redact", text: t("Esconder dos registros") },
	{ key: "neverStore", text: t("Nunca guardar") },
	{ key: "env", text: t("Variáveis que os workflows leem") },
];
const BASE = { sqlite: "SQLite", postgres: "Postgres", memory: t("Só na memória") };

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
			text: restart?.length ? t("Vale quando o app reiniciar") : setting.counts === "published" ? t("Vale no app publicado") : t("Guardado"),
			color: restart?.length ? "amber" : "green",
			action: (
				<Button
					compact
					variant="secondary"
					icon="undo"
					onClick={() => undo.mutate(id, { onSuccess: () => say({ text: t("Voltou como estava") }), onError: (error) => say({ text: error.message, color: "red" }) })}
				>
					{t("Desfazer")}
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
						<Button compact variant="secondary" label={t("Mudar {text}", { text: text.toLowerCase() })} onClick={() => setChanging({ setting, text })}>
							{t("Mudar")}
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
					<Panel title={t("Execuções")}>
						{RUNS.map(row)}
						<KeyValue label={t("Diário cifrado")}>
							<Status look={all.journalSealed ? "ok" : "off"}>{all.journalSealed ? t("Sim") : t("Não")}</Status>
						</KeyValue>
					</Panel>
					<Panel title={t("Segredos")}>{SECRETS.map(row)}</Panel>
				</>
			)}
			<Studio edits={!!can.build} />
			{can.build && !!all && (
				<Panel>
					<KeyValue label={t("Apagar todas as execuções")}>
						<Button compact variant="danger" icon="trash" onClick={() => setDeleting(true)}>
							{t("Apagar")}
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
			<KeyValue label={t("Nome")}>
				<Mono>{all.app.name}</Mono>
			</KeyValue>
			<KeyValue label="BLOK">
				<Mono>{all.blok.project ?? all.blok.running}</Mono>
				{all.blok.newest && upgrade && (
					<Button compact variant="secondary" icon="up" onClick={upgrade}>
						{t("Atualizar para {newest}", { newest: all.blok.newest })}
					</Button>
				)}
			</KeyValue>
			<KeyValue label={t("Banco")}>
				<Status look={all.database === "memory" ? "off" : "ok"}>{BASE[all.database]}</Status>
			</KeyValue>
			<KeyValue label={t("Filas e agenda")}>
				<Status look={all.workers ? "ok" : "off"}>{all.workers ? t("Rodam aqui") : t("Não rodam aqui")}</Status>
			</KeyValue>
			{all.restart.length > 0 && (
				<KeyValue label={t("Espera o app reiniciar")}>
					<Mono color="atxt">{all.restart.join(", ")}</Mono>
				</KeyValue>
			)}
		</>
	);
}

const THEMES: { value: ThemeChoice; text: string }[] = [
	{ value: "dark", text: t("Escuro") },
	{ value: "light", text: t("Claro") },
	{ value: "system", text: t("Do sistema") },
];

const LANGS: { value: LangChoice; text: string }[] = [
	{ value: "browser", text: t("Do navegador") },
	{ value: "en", text: "English" },
	{ value: "pt", text: "Português" },
];

/** What this browser remembers, and the AI account of who writes here. */
function Studio({ edits }: { edits: boolean }) {
	const [, setTheme, theme] = useTheme();
	const [motion, setMotion] = useMotion();
	const door = useDoor();
	return (
		<Panel title="Studio">
			<KeyValue label={t("Tema")}>
				<Tabs compact label={t("Tema")} items={THEMES} value={theme} onChange={setTheme} />
			</KeyValue>
			<KeyValue label={t("Idioma")}>
				<Tabs compact label={t("Idioma")} items={LANGS} value={chosenLang()} onChange={chooseLang} />
			</KeyValue>
			<KeyValue label={t("Animações")}>
				<Switch label={t("Animações")} checked={motion} onChange={setMotion} />
			</KeyValue>
			<KeyValue label={t("Atalhos")}>
				<Button compact variant="secondary" onClick={() => door("keys")}>
					{t("Ver")}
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
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button submit variant="primary" disabled={draft === now || set.isPending}>
						{t("Guardar")}
					</Button>
				</>
			}
		>
			<div className="st-form">
				{options ? (
					<Select label={text} value={draft} options={options.map((one) => ({ value: one, text: valueOf({ key, value: one }) }))} onChange={setDraft} />
				) : (
					<Input label={list ? t("Nomes") : t("Tempo")} multiline={list} value={draft} onChange={setDraft} placeholder={list ? t("cpf, telefone") : "10m"} />
				)}
				{set.error && (
					<p role="alert" className="err">
						{set.error.code === "invalid_settings" ? t("O BLOK não aceita este valor") : set.error.message}
					</p>
				)}
			</div>
		</Dialog>
	);
}

/** The word a person writes, so that a click alone never deletes everything. */
const WORD = t("apagar");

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
				say({ text: `${plural(deleted, t("execução apagada"), t("execuções apagadas"))}${left ? t(", {count}", { count: plural(left, t("ficou"), t("ficaram")) }) : ""}`, color: left ? "amber" : "green" });
				onClose();
			},
		});
	const title = isError ? t("Apagar execuções") : !data ? t("Contando") : data.wouldDelete ? t("Apagar {count}?", { count: plural(data.wouldDelete, t("execução"), t("execuções")) }) : t("Nada para apagar");
	return (
		<Dialog
			title={title}
			onClose={onClose}
			onSubmit={() => ready && send()}
			actions={
				<>
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button submit variant="danger" disabled={!ready}>
						{t("Apagar")}
					</Button>
				</>
			}
		>
			<div className="st-form">
				<p className="st-note">
					{t("Não dá para desfazer.")}{data?.open ? ` ${plural(data.open, t("em andamento fica"), t("em andamento ficam"))}.` : ""}
				</p>
				<Input label={t("Escreva {WORD}", { WORD })} value={word} onChange={setWord} />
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
