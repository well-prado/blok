import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { type ReactNode, useState } from "react";
import type { ApiError } from "@/api/client";
import { Button, Code, Dialog, Icon, Input, Mark, Mono, Skeleton, type Tone } from "@/ds";
import { idOf } from "@/edit/api";
import { nameOf } from "@/edit/names";
import { say as inWords } from "@/edit/words";
import { t } from "@/lib/lang";
import { diffLines } from "@/plans/files";
import { useSay } from "@/shell/Toasts";
import { type Waiting, type WaitingFile, type Way, barred, discard, isWorkflow, publish, publishing } from "./api";

const SAID: Record<WaitingFile["action"], [Tone, string]> = { create: ["green", t("novo")], edit: ["data", ""], move: ["data", t("mudou de nome")], delete: ["red", t("saiu")] };
const TESTS: Record<Waiting["tests"]["state"], [Tone, string]> = {
	passed: ["green", ""],
	failed: ["red", ""],
	running: ["amber", t("rodando")],
	none: ["port", t("nenhum")],
	unknown: ["port", t("o token não deixa ver")],
};
const WORDS: Record<string, string> = {
	head_changed: t("Alguém salvou outra coisa agora. Olhe de novo"),
	nothing_to_publish: t("Já foi publicado"),
	publish_conflict: t("O mesmo lugar mudou no projeto. Resolva num pull request"),
	branch_protected: t("Este projeto só aceita pull request"),
	only_pull_requests: t("Este projeto só aceita pull request"),
	not_ready: t("Ainda não dá para publicar"),
};
const wordsOf = (error: ApiError) => WORDS[error.code] ?? error.message;

export function PublishDialog({ onClose }: { onClose: () => void }) {
	// While it is open the tests may end, and somebody else may save.
	const { data: waiting, error, refetch } = useQuery(publishing.waiting(10_000));
	const [title, setTitle] = useState("");
	const [leaving, setLeaving] = useState(false);
	const cache = useQueryClient();
	const say = useSay();
	const go = useNavigate();
	const act = useMutation<Awaited<ReturnType<typeof publish>>, ApiError, { how: Way; anyway?: boolean }>({
		mutationFn: (ask) => publish({ ...ask, head: waiting?.head ?? "", message: title.trim() || undefined }),
		onSuccess: (done) => {
			onClose();
			if (done.how === "merge") return say({ text: t("Publicado em {into}", { into: waiting?.into }) });
			const { url, number } = done.pull;
			say({ text: t("Pull request {number} aberto", { number }), action: <Open url={url} /> });
		},
		onSettled: () => cache.invalidateQueries({ queryKey: ["publish"] }),
	});
	const drop = useMutation<unknown, ApiError>({
		mutationFn: () => discard(waiting?.head ?? ""),
		onSuccess: () => {
			onClose();
			say({ text: t("Descartado"), color: "amber" });
		},
		onSettled: () => {
			for (const key of ["publish", "edit", "workflow", "workflows"]) cache.invalidateQueries({ queryKey: [key] });
		},
	});
	const wrong = act.error ?? drop.error;
	const refused = wrong && (
		<p className="err" role="alert">
			<Mark color="red" />
			{wordsOf(wrong)}
		</p>
	);

	if (!waiting) {
		return (
			<Dialog title={t("Publicar")} onClose={onClose} actions={error ? <Button onClick={() => refetch()}>{t("Tentar de novo")}</Button> : undefined}>
				{error ? <p className="err">{wordsOf(error)}</p> : <Skeleton width={220} />}
			</Dialog>
		);
	}
	if (!waiting.head) {
		return (
			<Dialog title={t("Tudo publicado")} onClose={onClose} actions={<Button onClick={onClose}>{t("Fechar")}</Button>}>
				{refused}
			</Dialog>
		);
	}
	if (leaving) {
		return (
			<Dialog
				title={t("Descartar o que não foi publicado?")}
				onClose={() => setLeaving(false)}
				onSubmit={() => drop.mutate()}
				actions={
					<>
						<Button onClick={() => setLeaving(false)}>{t("Voltar")}</Button>
						<Button submit variant="danger" disabled={drop.isPending}>
							{t("Descartar")}
						</Button>
					</>
				}
			>
				<Files waiting={waiting} />
				{refused}
			</Dialog>
		);
	}

	const why = barred(waiting);
	const merge = waiting.ways.includes("merge");
	const { pull } = waiting;
	const first = waiting.problems.find((one) => one.severity === "error");
	const see = () => {
		onClose();
		if (first) go({ to: "/w/$", params: { _splat: first.workflow }, search: {} });
	};
	const busy = act.isPending;
	const usual = waiting.how === "merge" && merge ? "merge" : "pull_request";
	const submit = () => {
		if (busy) return;
		if (why === "problems") see();
		else if (usual === "merge" && !why) act.mutate({ how: "merge" });
		else if (!pull) act.mutate({ how: "pull_request" });
	};
	return (
		<Dialog
			title={why === "problems" ? t("Ainda não dá para publicar") : t("Publicar em {into}", { into: waiting.into })}
			width={560}
			onClose={onClose}
			onSubmit={submit}
			actions={
				<>
					<span style={{ marginRight: "auto" }}>
						<Button icon="trash" onClick={() => setLeaving(true)}>
							{t("Descartar")}
						</Button>
					</span>
					{pull ? (
						<Open url={pull.url} text={`Pull request ${pull.number}`} />
					) : (
						(usual === "pull_request" || why !== "problems") && (
							<Button submit={usual === "pull_request" && why !== "problems"} variant={usual === "pull_request" && why !== "problems" ? "primary" : "secondary"} disabled={busy} onClick={usual === "pull_request" && why !== "problems" ? undefined : () => act.mutate({ how: "pull_request" })}>
								{t("Abrir pull request")}
							</Button>
						)
					)}
					{why === "problems" ? (
						<Button submit variant="primary">
							{t("Ver no canvas")}
						</Button>
					) : (
						merge &&
						(why === "failed" ? (
							<Button variant="danger" disabled={busy} onClick={() => act.mutate({ how: "merge", anyway: true })}>
								{t("Publicar assim mesmo")}
							</Button>
						) : (
							<Button submit={usual === "merge"} variant={usual === "merge" || pull ? "primary" : "secondary"} disabled={busy || !!why} onClick={usual === "merge" ? undefined : () => act.mutate({ how: "merge" })}>
								{t("Publicar")}
							</Button>
						))
					)}
				</>
			}
		>
			<div className="plan">
				<Files waiting={waiting} />
				<div>
					{waiting.problems
						.filter((one) => one.severity === "error")
						.map((one) => (
							<Row key={`${one.workflow}${one.at}${one.code}${one.field}`} color="red" name={one.step ?? nameOf(one.workflow)} note={inWords(one)} tone="rtxt" />
						))}
					{waiting.conflict && <Row color="red" name={waiting.into} note={t("mudou no mesmo lugar")} tone="rtxt" />}
					<TestRows waiting={waiting} />
				</div>
				{!pull && why !== "problems" && <Input label={t("Título")} value={title} onChange={setTitle} placeholder={t("O que muda")} />}
				{refused}
			</div>
		</Dialog>
	);
}

function Row({ color, name, note, tone = "t3" }: { color: Tone; name: ReactNode; note: ReactNode; tone?: Tone }) {
	return (
		<div style={{ display: "flex", alignItems: "center", gap: 12, minHeight: 34 }}>
			<Mark color={color} />
			<span className="cut" style={{ flex: 1 }}>
				{name}
			</span>
			<Mono size={13} color={tone}>
				{note}
			</Mono>
		</div>
	);
}

/** Those that failed by name; the rest is a number. */
function TestRows({ waiting }: { waiting: Waiting }) {
	const { state, list } = waiting.tests;
	const [color, word] = TESTS[state];
	const passed = list.filter((one) => one.state === "passed").length;
	return (
		<>
			<Row color={color} name={t("Testes")} note={word || t("{passed} de {count}", { passed, count: list.length })} tone={state === "failed" ? "rtxt" : state === "passed" ? "gtxt" : "t3"} />
			{list
				.filter((one) => one.state === "failed")
				.map((one) => (
					<Row key={one.name} color="red" name={one.name} note={one.url ? <Outside url={one.url}>{t("ver")}</Outside> : t("falhou")} tone="rtxt" />
				))}
		</>
	);
}

function Files({ waiting }: { waiting: Waiting }) {
	return (
		<div className="plan-files">
			{waiting.files.map((one) => (
				<div key={one.file}>
					<OneFile file={one} head={waiting.head ?? ""} />
				</div>
			))}
		</div>
	);
}

function OneFile({ file, head }: { file: WaitingFile; head: string }) {
	const [open, setOpen] = useState(false);
	const read = useQuery({ ...publishing.file(file.file, head), enabled: open });
	const [color, word] = SAID[file.action];
	return (
		<>
			<button type="button" className="plan-group" aria-expanded={open} title={file.file} onClick={() => setOpen(!open)}>
				<Mark color={color} />
				<span className="cut" style={{ flex: 1 }}>
					{isWorkflow(file.file) ? nameOf(idOf(file.file)) : file.file}
				</span>
				<Mono size={12} color="t3">
					{word || `+${file.added} −${file.removed}`}
				</Mono>
				<span style={{ display: "flex", transform: open ? "rotate(180deg)" : undefined }}>
					<Icon name="down" />
				</span>
			</button>
			{open && read.data?.diff && (
				<div className="plan-diff scr">
					<Code lines={diffLines(read.data.diff)} />
				</div>
			)}
			{open && read.isError && <p className="err" style={{ padding: "8px 20px" }}>{read.error.message}</p>}
		</>
	);
}

const Outside = ({ url, children }: { url: string; children: ReactNode }) => (
	<a href={/^https?:\/\//.test(url) ? url : undefined} target="_blank" rel="noopener noreferrer">
		{children}
	</a>
);

const Open = ({ url, text = t("Abrir") }: { url: string; text?: string }) => (
	<Button variant="secondary" icon="branch" onClick={() => /^https?:\/\//.test(url) && window.open(url, "_blank", "noopener,noreferrer")}>
		{text}
	</Button>
);
