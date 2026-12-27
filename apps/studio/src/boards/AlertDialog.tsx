import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { ApiError } from "@/api/client";
import { observe, rangeOf } from "@/api/observe";
import { type Source, planQueries, useWrite } from "@/api/plans";
import { pretty } from "@/blocks/write";
import { Button, Dialog, Input, Lines, Select } from "@/ds";
import { t } from "@/lib/lang";
import { useTakeBack } from "@/plans/undo";
import { useSay } from "@/shell/Toasts";
import { useWorkflowOptions } from "./TileDialog";
import { type Asked, GROUP, type Line, type RuleFile, type Target, WATCHES, type Watch, alertName, makeRule, readRule, spanText, targetText, targetsOf, titleOf, watched, withRule } from "./rules";
import { nameOf, paint, spanOf, unitText } from "./series";

const SPANS = ["1m", "5m", "10m", "30m", "1h"];
const MAIL = "mail";
const HOOK = "webhooks";

/** A new alert, or one of the file, to be changed or taken out. */
export function AlertDialog({ source, file, line, onClose }: { source: Source; file: RuleFile; line?: Line; onClose: () => void }) {
	const say = useSay();
	const write = useWrite();
	const takeBack = useTakeBack();
	const rule = line?.rule;
	const read = rule && readRule(rule.expr);
	const [ask, setAsk] = useState<Omit<Asked, "limit">>(read ?? { watch: "part", workflow: "" });
	const [limit, setLimit] = useState(read ? String(read.limit).replace(".", ",") : WATCHES.part.limit);
	const [expr, setExpr] = useState(rule && !read ? rule.expr : undefined);
	const [span, setSpan] = useState(rule ? (rule.for ?? "0") : "5m");
	const known = targetsOf(file);
	const usual = rule?.notify ?? (line ? undefined : file.groups.find(({ name }) => name === GROUP)?.notify) ?? undefined;
	const asUsual = file.defaults?.notify ?? file.groups[line?.at?.[0] ?? -1]?.notify;
	const [who, setWho] = useState(usual ? JSON.stringify(usual[0] ?? null) : asUsual?.length ? "" : (JSON.stringify(known[0] ?? null) as string));
	const [address, setAddress] = useState("");
	const blocks = useQuery(planQueries.shelf()).data?.blocks ?? [];
	const has = (name: string) => blocks.some((block) => block.name === name && block.has);
	const workflows = useWorkflowOptions();
	const about = WATCHES[ask.watch];
	const number = Number(limit.replace(",", "."));

	const fresh = who === MAIL || who === HOOK;
	const goodAddress = who === MAIL ? /^\S+@\S+\.\S+$/.test(address) : /^https?:\/\/\S+$/.test(address);
	const ready = (expr === undefined ? limit.trim() !== "" && Number.isFinite(number) && number >= 0 : !!expr.trim()) && (!fresh || goodAddress) && !write.isPending;
	const notify = (): Target[] | undefined => {
		if (who === MAIL) return [{ via: "mail", to: address }];
		if (who === HOOK) return [{ via: "webhooks", url: address }];
		if (!who) return undefined;
		const one = JSON.parse(who) as Target | null;
		// More than one place was written by hand: they stay unless another is chosen.
		return usual && JSON.stringify(usual[0]) === who ? usual : one ? [one] : [];
	};

	const send = (next: RuleFile, done: string) =>
		write.mutate(
			{ files: { [source.file]: { text: pretty(next, source.text), base: source.hash } } },
			{
				onSuccess: (plan) => {
					say({ text: done, action: takeBack(plan.id) });
					onClose();
				},
			},
		);
	const save = () => {
		if (!ready) return;
		const taken = file.groups.flatMap((group) => group.rules.map(({ alert }) => alert));
		const next =
			expr !== undefined && rule
				? { ...rule, expr: expr.trim(), for: span, notify: notify() }
				: makeRule({ ...ask, limit: number }, span, notify(), rule?.alert ?? alertName(about.title, ask.workflow, taken), rule);
		send(withRule(file, line?.at, next), rule ? t("Alerta salvo") : t("Alerta criado"));
	};
	const wrong = write.error instanceof ApiError && write.error.code === "changed" ? t("Alguém mudou os alertas. Abra de novo") : write.error?.message;

	return (
		<Dialog
			title={rule ? titleOf(rule.alert, rule.annotations) : t("Novo alerta")}
			width={520}
			onClose={onClose}
			onSubmit={save}
			actions={
				<>
					{line?.at && (
						<>
							<Button variant="danger" icon="trash" disabled={write.isPending} onClick={() => send(withRule(file, line.at, undefined), t("Alerta apagado"))}>
								{t("Apagar")}
							</Button>
							<span style={{ flex: 1 }} />
						</>
					)}
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					<Button variant="primary" submit disabled={!ready}>
						{rule ? t("Salvar") : t("Criar")}
					</Button>
				</>
			}
		>
			<div className="fields">
				{expr === undefined ? (
					<>
						<div className="pair">
							<Select
								label={t("Quando")}
								value={ask.watch}
								options={Object.entries(WATCHES).map(([value, { text }]) => ({ value, text }))}
								onChange={(value) => {
									setAsk({ ...ask, watch: value as Watch });
									setLimit(WATCHES[value as Watch].limit);
								}}
							/>
							<Select label={t("De")} value={ask.workflow} options={[{ value: "", text: t("Qualquer workflow") }, ...workflows]} onChange={(workflow) => setAsk({ ...ask, workflow })} />
						</div>
						<div className="pair">
							<Input label={t("Passar de ({sign})", { sign: about.sign })} value={limit} onChange={setLimit} />
							<Span value={span} onChange={setSpan} />
						</div>
						<Seen expr={watched(ask)} limit={Number.isFinite(number) ? number : 0} unit={about.unit} />
					</>
				) : (
					<>
						<Input label="PromQL" multiline rows={4} value={expr} onChange={setExpr} />
						<Span value={span} onChange={setSpan} />
					</>
				)}
				<Select
					label={t("Avisar")}
					value={who}
					options={[
						...(asUsual?.length ? [{ value: "", text: t("{value} (como os outros)", { value: asUsual.map(targetText).join(", ") }) }] : []),
						...known.map((one) => ({ value: JSON.stringify(one), text: targetText(one) })),
						...(has("@blok/mail") ? [{ value: MAIL, text: t("Outro e-mail") }] : []),
						...(has("@blok/webhooks") ? [{ value: HOOK, text: t("Outro endereço") }] : []),
						{ value: "null", text: t("Ninguém, só mostrar aqui") },
					]}
					onChange={setWho}
				/>
				{fresh && <Input key={who} label={who === MAIL ? t("E-mail") : t("Endereço")} placeholder={who === MAIL ? t("voce@exemplo.com") : "https://"} value={address} onChange={setAddress} />}
				{wrong && (
					<p role="alert" className="plan-note" style={{ color: "var(--rtxt)" }}>
						{wrong}
					</p>
				)}
			</div>
		</Dialog>
	);
}

function Span({ value, onChange }: { value: string; onChange: (value: string) => void }) {
	const options = [{ value: "0", text: t("Na hora") }, ...SPANS.map((one) => ({ value: one, text: spanText(one) }))];
	return <Select label={t("Por")} value={value} options={options.some((one) => one.value === value) ? options : [{ value, text: spanText(value) }, ...options]} onChange={onChange} />;
}

/** The last hours of what is watched, with the line it must not pass. */
function Seen({ expr, limit, unit }: { expr: string; limit: number; unit: string }) {
	const span = spanOf(360);
	const read = useQuery(observe.line(expr, span));
	const { start, end } = rangeOf(span);
	const series = (read.data ?? []).map((one) => ({ ...one, name: nameOf({ workflow: one.labels.workflow ?? "" }) }));
	return (
		<section aria-label={t("Últimas 6 h")}>
			<Lines label={t("Últimas 6 h")} lines={paint(series)} start={start} end={end} step={span.step} height={130} limit={limit} format={(value) => unitText(value, unit)} />
		</section>
	);
}
