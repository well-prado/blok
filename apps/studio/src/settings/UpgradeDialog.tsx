import { useQuery } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import type { ApiError } from "@/api/client";
import { type Plan, type PlanFile, applyPlan, dropPlan, makePlan, planText, useProjectChange, writePlanFile } from "@/api/plans";
import { Button, Code, Dialog, Mark, Mono, Skeleton, Status } from "@/ds";
import { t } from "@/lib/lang";
import { useSay } from "@/shell/Toasts";

/** Shows what a newer BLOK changes in the project, and does it once the person agrees. */
export function UpgradeDialog({ from, onClose }: { from: string; onClose: () => void }) {
	const [plan, setPlan] = useState<Plan | null>(null);
	const [choosing, setChoosing] = useState<PlanFile | null>(null);
	const say = useSay();
	const make = useProjectChange(() => makePlan({ do: "upgrade" }));
	const apply = useProjectChange(applyPlan);
	const asked = useRef(false);
	const { mutate } = make;
	useEffect(() => {
		// The strict mode of React runs this twice, and a plan downloads a release.
		if (asked.current) return;
		asked.current = true;
		mutate(undefined, { onSuccess: setPlan });
	}, [mutate]);
	const close = () => {
		if (plan) dropPlan(plan.id).catch(() => {});
		onClose();
	};
	const open = plan?.files.filter((file) => file.conflict) ?? [];
	const broken = plan?.check?.problems.filter((one) => one.severity === "error") ?? [];
	const send = () =>
		plan &&
		apply.mutate(plan.id, {
			onSuccess: ({ blokctl }) => {
				say(blokctl && !blokctl.installed ? { text: t("Rode blokctl upgrade no terminal"), color: "amber" } : { text: t("Atualizado. Reinicie o blokctl dev") });
				onClose();
			},
		});
	if (plan && choosing) return <Choose plan={plan} file={choosing} onDone={(next) => { if (next) setPlan(next); setChoosing(null); }} />;
	const newest = make.error?.code === "nothing_to_do" || (!!plan && !plan.release);
	const error: ApiError | null = (newest ? null : make.error) ?? apply.error;
	if (newest) {
		return (
			<Dialog title={t("Atualizar o BLOK")} onClose={close}>
				<Status look="ok">{t("Já está na versão mais nova")}</Status>
			</Dialog>
		);
	}
	return (
		<Dialog
			title={plan?.release ? t("{value} para {value2}", { value: short(from), value2: short(plan.release) }) : t("Atualizar o BLOK")}
			width={560}
			onClose={close}
			onSubmit={() => plan && !open.length && !apply.isPending && send()}
			actions={
				<>
					<Button onClick={close}>{t("Agora não")}</Button>
					<Button submit variant="primary" disabled={!plan || open.length > 0 || apply.isPending}>
						{t("Atualizar")}
					</Button>
				</>
			}
		>
			{make.isPending || make.isIdle ? (
				<div className="st-form" role="status" aria-label={t("Preparando")}>
					{[260, 200, 300].map((width) => (
						<Skeleton key={width} width={width} height={14} />
					))}
				</div>
			) : (
				<div className="st-files scr">
					{plan?.files.map((file) => (
						<div key={file.file} className="it" style={{ minHeight: 44 }}>
							<Mark color={file.conflict ? "red" : "green"} />
							<span className="cut" style={{ flex: 1 }} title={file.file}>
								{file.file}
							</span>
							{file.conflict ? (
								<Button compact variant="secondary" onClick={() => setChoosing(file)}>
									{t("Escolher")}
								</Button>
							) : (
								<Mono color="t3">{`+${file.lines.added} -${file.lines.removed}`}</Mono>
							)}
						</div>
					))}
				</div>
			)}
			{broken.length > 0 && (
				<p role="alert" className="err">
					<Mark color="red" />
					{broken.length === 1 ? broken[0]?.message : t("{count} erros aparecem depois", { count: broken.length })}
				</p>
			)}
			{error && (
				<p role="alert" className="err">
					<Mark color="red" />
					{error.message}
				</p>
			)}
		</Dialog>
	);
}

const short = (version: string) => version.replace(/^\d+\.\d+\.\d+-/, "");

/** Two versions of the same lines: the person keeps one of them, the rest is joined in both. */
function Choose({ plan, file, onDone }: { plan: Plan; file: PlanFile; onDone: (next?: Plan) => void }) {
	const text = useQuery({ queryKey: ["plan", plan.id, file.file], queryFn: () => planText(plan.id, file.file) });
	const write = useProjectChange((chosen: string) => writePlanFile(plan.id, file.file, chosen));
	const sides = text.data?.conflict;
	const error = write.error ?? text.error;
	const side = (title: string, chosen: string, other: string) => (
		<div className="st-side">
			<div className="bar">
				{title}
				<Button compact variant="secondary" disabled={write.isPending} onClick={() => write.mutate(chosen, { onSuccess: onDone })}>
					{t("Ficar com esta")}
				</Button>
			</div>
			<Code lines={marked(chosen, other)} />
		</div>
	);
	return (
		<Dialog title={file.file} width={1040} onClose={() => onDone()}>
			{sides ? (
				<div className="st-sides">
					{side(t("Sua"), sides.mine, sides.theirs)}
					{side(t("Do BLOK"), sides.theirs, sides.mine)}
				</div>
			) : (
				!error && <Skeleton width="100%" height={240} radius={12} />
			)}
			{error && (
				<p role="alert" className="err">
					{error.message}
				</p>
			)}
		</Dialog>
	);
}

/** The lines of one side, with the ones the other does not have standing out. */
export function marked(text: string, other: string) {
	const there = new Set(other.split("\n"));
	return text.split("\n").map((line) => ({ text: line, active: !there.has(line) }));
}
