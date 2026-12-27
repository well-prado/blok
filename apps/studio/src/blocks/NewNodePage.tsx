import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { ApiError } from "@/api/client";
import { useAbout, useCan } from "@/api/hooks";
import { applyPlan, dropPlan, makePlan, planQueries, planText, refusal, writePlanFile } from "@/api/plans";
import type { NodeContract, Schema } from "@/api/types";
import { Button, Input, Mark, Mono, Panel, Skeleton, cx } from "@/ds";
import { t } from "@/lib/lang";
import { Header, Page, Trouble } from "@/shell/Page";
import { Command } from "@/shell/copy";
import { closed, firstCode, idOf, pretty, readErrors, readJson, readPorts, sample, writable } from "./write";

const EMPTY: Schema = { type: "object", additionalProperties: false } as Schema;

interface Wish {
	id: string;
	runtime: string;
	input: Schema;
	output: Schema;
	errors: string[];
	why: string;
}

/** The terminal's own new node, with the contract that was asked for, a first answer that fits it and a first test. */
async function create(wish: Wish): Promise<string> {
	const plan = await makePlan({ do: "newNode", node: wish.id, runtime: wish.runtime });
	try {
		let last = plan;
		for (const { file } of plan.files) {
			const after = (await planText(plan.id, file)).after ?? "";
			if (file.endsWith(".contract.json")) {
				const contract = readJson<NodeContract & { reuse?: object }>(after) ?? ({} as NodeContract);
				const { input, output, errors, why } = wish;
				last = await writePlanFile(plan.id, file, pretty({ ...closed({ ...contract, input, output, errors }), reuse: { checked: [], why } }));
			} else if (file.endsWith(".test.json")) {
				const test = readJson<object>(after) ?? {};
				last = await writePlanFile(plan.id, file, pretty({ ...test, cases: [{ name: t("responde"), input: sample(wish.input), expect: { output: {} } }] }));
			} else if (/^nodes\//.test(file)) {
				last = await writePlanFile(plan.id, file, firstCode(file, after, wish.output));
			}
		}
		const wrong = refusal(last);
		if (wrong) throw new ApiError(422, wrong.code, wrong.message);
		await applyPlan(plan.id);
		return wish.id;
	} catch (error) {
		dropPlan(plan.id);
		throw error;
	}
}

export function NewNodePage() {
	const go = useNavigate();
	const cache = useQueryClient();
	const can = useCan();
	const about = useAbout().data;
	const languages = useQuery({ ...planQueries.languages(), enabled: !!can.build });
	const known = writable(languages.data ?? []);
	const [name, setName] = useState("");
	const [picked, setPicked] = useState<string>();
	const [into, setInto] = useState("");
	const [out, setOut] = useState("");
	const [errors, setErrors] = useState("");
	const [why, setWhy] = useState("");
	const [tried, setTried] = useState(false);
	// The language the app already has, before one it would start with.
	const enabled = languages.data?.find((one) => one.enabled && known.some((ready) => `runtime.${ready.value}` === one.runtimeId));
	const runtime = picked ?? enabled?.runtimeId.replace("runtime.", "") ?? known.find((one) => one.ready)?.value ?? "";
	const language = known.find((one) => one.value === runtime);
	const id = idOf(name, about?.app ?? "app");
	const input = readPorts(into, EMPTY);
	const output = readPorts(out, EMPTY);
	const make = useMutation({
		mutationFn: create,
		onSuccess: async (made) => {
			// The app loads it a moment later.
			await new Promise((done) => setTimeout(done, 1_000));
			await cache.invalidateQueries();
			go({ to: "/blocks/edit/$", params: { _splat: made }, replace: true });
		},
	});
	const send = () => {
		setTried(true);
		if (!id || !language?.ready || !("schema" in input) || !("schema" in output) || make.isPending) return;
		make.mutate({ id, runtime, input: input.schema, output: output.schema, errors: readErrors(errors), why });
	};
	const wrong = (read: typeof input) => (tried && "error" in read ? read.error : undefined);
	return (
		<Page label={t("Bloco novo")}>
			<Header path={[{ text: t("Blocos"), link: { to: "/blocks" } }]} title={t("novo")} />
			<div className="page-body scr">
				{about && !can.build ? (
					<Trouble error={new ApiError(403, "read_only", "")} retry={() => {}} />
				) : languages.isError ? (
					<Trouble error={languages.error} retry={languages.refetch} />
				) : (
					<form
						style={{ width: "100%", maxWidth: 520, margin: "0 auto" }}
						onSubmit={(event) => {
							event.preventDefault();
							send();
						}}
					>
						<Panel title={t("Bloco")}>
							<div className="write-in">
								<Input label={t("Nome")} value={name} onChange={setName} placeholder={t("pontos")} autoFocus error={tried && !id ? t("Dê um nome") : undefined} />
								{id && <Mono color="t3">{id}</Mono>}
								<fieldset className="langs">
									<legend>{t("Linguagem")}</legend>
									{languages.isPending
										? [84, 80, 60, 40].map((width) => <Skeleton key={width} width={width} height={32} radius={9} />)
										: known.map((one) => (
												<button key={one.value} type="button" aria-pressed={one.value === runtime} className={cx("b", one.value === runtime && "so")} style={{ height: 32, padding: "0 10px", color: one.ready ? undefined : "var(--t3)" }} onClick={() => setPicked(one.value)}>
													{one.text}
												</button>
											))}
								</fieldset>
								{language && !language.ready && (
									<div className="plan-note" style={{ flexWrap: "wrap" }}>
										<Mark color="amber" />
										{t("Falta instalar")}
										{language.install && <Command line={language.install} />}
									</div>
								)}
								<Input label={t("Entra")} value={into} onChange={setInto} multiline rows={3} placeholder={t("cliente: texto")} error={wrong(input)} />
								<Input label={t("Sai")} value={out} onChange={setOut} multiline rows={3} placeholder={t("pontos: número")} error={wrong(output)} />
								<Input label={t("Erros")} value={errors} onChange={setErrors} placeholder={t("sem_cliente")} />
								<Input label={t("Por que não um pronto")} value={why} onChange={setWhy} mono={false} />
								{make.error && (
									<p className="err" role="alert">
										<Mark color="red" />
										{make.error.message}
									</p>
								)}
								<div style={{ display: "flex", justifyContent: "flex-end" }}>
									<Button variant="primary" submit disabled={make.isPending || !language?.ready}>
										{make.isPending ? t("Criando") : t("Criar")}
									</Button>
								</div>
							</div>
						</Panel>
					</form>
				)}
			</div>
		</Page>
	);
}
