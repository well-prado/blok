import { useInfiniteQuery } from "@tanstack/react-query";
import { useState } from "react";
import { v1 } from "@/api/client";
import { Button, Empty, Mono, Panel, Select, Skeleton, Status, Table } from "@/ds";
import { useNow } from "@/lib/clock";
import { ago, moment } from "@/lib/format";
import { t } from "@/lib/lang";
import { Trouble } from "@/shell/Page";
import { useKeys } from "./KeysPage";
import { Places } from "./Places";
import { type Act, actOf } from "./acts";

const COLUMNS = [
	{ name: t("Quando"), width: "90px" },
	{ name: t("Quem"), width: "minmax(110px, 0.7fr)" },
	{ name: t("O quê"), width: "minmax(170px, 1fr)" },
	{ name: t("Em"), width: "minmax(170px, 1.4fr)" },
	{ name: "", width: "130px" },
];

/** Who did what, the newest first. */
export function RecordPage() {
	const [key, setKey] = useState("");
	const keys = useKeys().data ?? [];
	const now = useNow(30_000);
	const list = useInfiniteQuery({
		queryKey: ["studio-record", key],
		queryFn: ({ pageParam }) => v1<{ acts: Act[]; next: string | null }>("/audit", { query: { key, before: pageParam } }),
		initialPageParam: undefined as string | undefined,
		getNextPageParam: (page) => page.next ?? undefined,
		refetchInterval: (query) => ((query.state.data?.pages.length ?? 0) > 1 ? false : 10_000),
	});
	const acts = list.data?.pages.flatMap((page) => page.acts) ?? [];
	return (
		<Places
			at="/settings/record"
			action={
				keys.length > 0 && (
					<div className="st-who">
						<Select label={t("Quem")} value={key} options={[{ value: "", text: t("Todos") }, ...keys.map((one) => ({ value: one.id, text: one.name }))]} onChange={setKey} />
					</div>
				)
			}
		>
			{list.isError && !list.data ? (
				<Trouble error={list.error} retry={list.refetch} />
			) : list.isPending ? (
				<Skeleton width="100%" height={420} radius={20} />
			) : acts.length === 0 ? (
				<div className="page-mid">
					<Empty title={key ? t("Nada desta chave") : t("Nada feito ainda")} />
				</div>
			) : (
				<Panel>
					<Table
						label={t("Registro")}
						columns={COLUMNS}
						minWidth={760}
						rows={acts.map((act) => {
							const { text, about: id, run } = actOf(act);
							const about = keys.find((one) => one.id === id)?.name ?? id;
							return {
								key: act.id,
								link: run ? { to: "/runs/$id", params: { id: run } } : undefined,
								cells: [
									<span key="at" title={moment(act.atMs)}>
										<Mono color="t2">{ago(act.atMs, now)}</Mono>
									</span>,
									act.who,
									text,
									<span key="about" title={about}>
										<Mono color="t2">{about}</Mono>
									</span>,
									act.status == null ? (
										<Status key="end" look="wait">
											{t("sem resposta")}
										</Status>
									) : (
										act.status >= 400 && (
											<Status key="end" look="fail">
												{act.status === 401 || act.status === 403 ? t("recusado") : t("não deu certo")}
											</Status>
										)
									),
								],
							};
						})}
					/>
				</Panel>
			)}
			{list.hasNextPage && (
				<div className="st-more">
					<Button variant="secondary" disabled={list.isFetchingNextPage} onClick={() => list.fetchNextPage()}>
						{t("Mais")}
					</Button>
				</div>
			)}
		</Places>
	);
}
