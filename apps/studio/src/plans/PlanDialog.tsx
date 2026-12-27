import { useQuery } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { ApiError } from "@/api/client";
import { type Plan, type PlanAsk, type PlanFile, dropPlan, makePlan, planQueries, refusal, useApply } from "@/api/plans";
import { connectorName } from "@/blocks/words";
import { Button, Code, Dialog, Icon, Input, Mark, Mono, Select, Skeleton, Tick } from "@/ds";
import { t } from "@/lib/lang";
import { useSay } from "@/shell/Toasts";
import { useTakeBack } from "./undo";
import { type Kind, diffLines, groups, left } from "./files";

/** What a bring needs to be told first. */
export interface Choices {
	adapters?: string[];
	with?: { name: string; description: string }[];
}

type Bring = Exclude<PlanAsk, { do: "write" | "newNode" }>;

const WORDS: Record<Kind, [one: string, many: string]> = {
	nodes: [t("bloco"), t("blocos")],
	workflows: ["workflow", "workflows"],
	queries: [t("consulta"), t("consultas")],
	migrations: [t("mudança no banco"), t("mudanças no banco")],
	changed: [t("arquivo muda"), t("arquivos mudam")],
	other: [t("outro arquivo"), t("outros arquivos")],
};

/**
 * Shows what comes into the project before it does: the plan is made while the dialog opens, and made again when a
 * choice changes. Closing it forgets the plan.
 */
export function PlanDialog({ title, ask, choices = {}, onClose, onDone }: { title: string; ask: Bring; choices?: Choices; onClose: () => void; onDone?: (plan: Plan) => void }) {
	const say = useSay();
	const [adapter, setAdapter] = useState(choices.adapters?.includes("sql") ? "sql" : choices.adapters?.[0]);
	const [parts, setParts] = useState<string[]>([]);
	const [access, setAccess] = useState("");
	const [rule, setRule] = useState("");
	const [plan, setPlan] = useState<Plan>();
	const [error, setError] = useState<ApiError>();
	const [open, setOpen] = useState<Kind>();
	const apply = useApply();
	const takeBack = useTakeBack();
	const kept = useRef(false);
	const whole = JSON.stringify(ask.do === "addBlock" ? { ...ask, adapter, with: parts, access: rule || undefined } : ask.do === "addRecipe" ? { ...ask, access: rule || undefined } : ask);

	useEffect(() => {
		let over = false;
		let made: string | undefined;
		setPlan(undefined);
		setError(undefined);
		makePlan(JSON.parse(whole)).then(
			(next) => {
				made = next.id;
				if (over) dropPlan(next.id);
				else setPlan(next);
			},
			(failed) => !over && setError(failed instanceof ApiError ? failed : new ApiError(0, "unknown", String(failed))),
		);
		return () => {
			over = true;
			if (made && !kept.current) dropPlan(made);
		};
	}, [whole]);

	const bring = () => {
		if (!plan || apply.isPending) return;
		kept.current = true;
		apply.mutate(plan.id, {
			onSuccess: (done) => {
				say({ text: done.restart?.length ? t("Trazido. Rode blokctl dev de novo") : t("Trazido"), action: takeBack(plan.id) });
				onClose();
				onDone?.(plan);
			},
			onError: () => {
				kept.current = false;
			},
		});
	};
	const { connect, steps } = left(plan?.said);
	const wrong = plan && refusal(plan);
	const asksRule = error?.code === "access_rule_needed" || !!rule;
	const failed = apply.error ?? (asksRule && error?.code === "access_rule_needed" ? undefined : error);
	return (
		<Dialog
			title={title}
			width={560}
			onClose={onClose}
			onSubmit={() => (asksRule && access !== rule ? setRule(access) : bring())}
			actions={
				<>
					<Button onClick={onClose}>{t("Cancelar")}</Button>
					{asksRule && access !== rule ? (
						<Button variant="primary" submit disabled={!access}>
							{t("Continuar")}
						</Button>
					) : (
						<Button variant="primary" submit disabled={!plan || !!wrong || apply.isPending}>
							{t("Trazer")}
						</Button>
					)}
				</>
			}
		>
			<div className="plan">
				{(choices.adapters?.length ?? 0) > 1 && <Select label={t("Guarda em")} value={adapter ?? ""} options={(choices.adapters ?? []).map((one) => ({ value: one, text: one }))} onChange={setAdapter} />}
				{!!choices.with?.length && (
					<fieldset className="plan-with">
						<legend>{t("Com")}</legend>
						{choices.with.map((part) => (
							<label key={part.name} title={part.description}>
								<Tick label={part.name} checked={parts.includes(part.name)} onChange={(on) => setParts(on ? [...parts, part.name] : parts.filter((one) => one !== part.name))} />
								{part.name}
							</label>
						))}
					</fieldset>
				)}
				{asksRule && <Input label={t("Regra de acesso das rotas")} value={access} onChange={setAccess} autoFocus />}
				{failed ? (
					<p className="err" role="alert">
						<Mark color="red" />
						{failed.message}
					</p>
				) : plan ? (
					<Files plan={plan} open={open} onOpen={(kind) => setOpen(kind === open ? undefined : kind)} />
				) : (
					!asksRule && (
						<div className="plan-files" aria-busy="true">
							{[120, 150, 100].map((width) => (
								<div key={width} className="plan-group">
									<Skeleton width={width} />
								</div>
							))}
						</div>
					)
				)}
				{connect.length > 0 && (
					<p className="plan-note">
						<Mark color="amber" />
						{t("Falta conectar")} {connect.map(connectorName).join(", ")}
					</p>
				)}
				{steps.length > 0 && (
					<details className="plan-note">
						<summary>{t("Depois de trazer")}</summary>
						<ul>
							{steps.map((step) => (
								<li key={step}>{step}</li>
							))}
						</ul>
					</details>
				)}
				{wrong && (
					<p className="err" role="alert">
						<Mark color="red" />
						{wrong.message}
					</p>
				)}
			</div>
		</Dialog>
	);
}

function Files({ plan, open, onOpen }: { plan: Plan; open?: Kind; onOpen: (kind: Kind) => void }) {
	const all = groups(plan.files);
	if (!all.length) return <p className="plan-note">{t("Nada muda: o app já tem isto")}</p>;
	return (
		<div className="plan-files">
			{all.map(([kind, files]) => (
				<div key={kind}>
					<button type="button" className="plan-group" aria-expanded={open === kind} onClick={() => onOpen(kind)}>
						<Mark color={kind === "changed" ? "amber" : "green"} />
						<span style={{ flex: 1 }}>
							{files.length} {WORDS[kind][files.length === 1 ? 0 : 1]}
						</span>
						<span style={{ display: "flex", transform: open === kind ? "rotate(180deg)" : undefined }}>
							<Icon name="down" />
						</span>
					</button>
					{open === kind && files.map((file) => <OneFile key={file.file} plan={plan.id} file={file} />)}
				</div>
			))}
		</div>
	);
}

function OneFile({ plan, file }: { plan: string; file: PlanFile }) {
	const [open, setOpen] = useState(false);
	const read = useQuery({ ...planQueries.file(plan, file.file), enabled: open });
	return (
		<>
			<button type="button" className="plan-file" aria-expanded={open} onClick={() => setOpen(!open)}>
				<Mono size={12}>{file.file}</Mono>
				<Mono size={12} color="t3">
					{file.lines.added > 0 && `+${file.lines.added}`} {file.lines.removed > 0 && `-${file.lines.removed}`}
				</Mono>
			</button>
			{open && read.data?.diff && (
				<div className="plan-diff scr">
					<Code lines={diffLines(read.data.diff)} />
				</div>
			)}
		</>
	);
}
