import { useState } from "react";
import { Button, Dialog, Mono, Panel, Skeleton, Status, Table } from "@/ds";
import { t } from "@/lib/lang";
import { Trouble } from "@/shell/Page";
import { useSay } from "@/shell/Toasts";
import { Places } from "./Places";
import { type Language, useLanguages } from "./api";
import { languageOf } from "./words";

const COLUMNS = [
	{ name: t("Linguagem"), width: "minmax(160px, 1fr)" },
	{ name: t("Versão"), width: "minmax(120px, 1fr)" },
	{ name: t("Neste app"), width: "minmax(100px, 1fr)" },
	{ name: "", width: "110px", align: "right" as const },
];

export function LanguagesPage() {
	const list = useLanguages();
	const [missing, setMissing] = useState<Language | null>(null);
	// The ones this app uses come first, then the ones that would run here.
	const rank = (one: Language) => (one.enabled ? 0 : one.ready ? 1 : 2);
	const rows = (list.data ?? []).toSorted((a, b) => rank(a) - rank(b) || a.displayName.localeCompare(b.displayName));
	return (
		<Places at="/settings/languages">
			{list.isError && !list.data ? (
				<Trouble error={list.error} retry={list.refetch} />
			) : list.isPending ? (
				<Skeleton width="100%" height={420} radius={20} />
			) : (
				<Panel>
					<Table
						label={t("Linguagens")}
						columns={COLUMNS}
						minWidth={540}
						rows={rows.map((one) => ({
							key: one.runtimeId,
							cells: [
								<Status key="name" look={one.ready ? "ok" : one.enabled ? "fail" : "off"}>
									{one.displayName}
								</Status>,
								<Mono key="version" color={one.ready ? "t2" : "t3"}>
									{languageOf(one).version || (one.ready ? "" : t("falta"))}
								</Mono>,
								<span key="here" style={{ color: "var(--t2)" }}>
									{one.enabled ? t("Ligada") : ""}
								</span>,
								!one.ready && (
									<Button key="install" compact variant="secondary" label={t("Instalar {displayName}", { displayName: one.displayName })} onClick={() => setMissing(one)}>
										{t("Instalar")}
									</Button>
								),
							],
						}))}
					/>
				</Panel>
			)}
			{missing && <Install language={missing} onClose={() => setMissing(null)} />}
		</Places>
	);
}

/** The Studio installs nothing on the computer: it gives the command. */
function Install({ language, onClose }: { language: Language; onClose: () => void }) {
	const say = useSay();
	const { missing } = languageOf(language);
	const copy = (text: string) =>
		navigator.clipboard.writeText(text).then(
			() => say({ text: t("Comando copiado") }),
			() => say({ text: t("O navegador não deixou copiar"), color: "red" }),
		);
	return (
		<Dialog title={t("Instalar {displayName}", { displayName: language.displayName })} width={560} onClose={onClose}>
			<div className="st-form">
				{missing.map((one) => (
					<div key={one.binary} className="st-command">
						<Mono>{one.installInstruction}</Mono>
						<Button compact icon="copy" label={t("Copiar")} onClick={() => copy(one.installInstruction)} />
					</div>
				))}
			</div>
		</Dialog>
	);
}
