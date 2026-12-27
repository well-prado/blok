import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useRef, useState } from "react";
import { useAbout } from "@/api/hooks";
import { type LogFilter, type Series, observe, rangeOf } from "@/api/observe";
import { type Bar, Button, Columns, Empty, Search, Skeleton } from "@/ds";
import { count } from "@/lib/format";
import { t } from "@/lib/lang";
import { Header, Page } from "@/shell/Page";
import { LogLines } from "./LogLines";
import { BoardBar, Missing, Range } from "./parts";
import { type LogSearch, RANGES } from "./search";
import { spanOf } from "./series";

const PAGE = 200;
const MOST = 1000;

/** The lines of each stretch, and how many of them are errors. */
export function barsOf(series: Series[], start: number, end: number, step: number): Bar[] {
	const bars = Array.from({ length: Math.max(1, Math.round((end - start) / step)) }, (_, index): Bar => ({ at: start + index * step, value: 0, bad: 0 }));
	for (const { labels, points } of series) {
		for (const [at, value] of points) {
			// A point is the count of the stretch that ends in it.
			const bar = bars[Math.round((at - start) / step) - 1];
			if (!bar) continue;
			bar.value += value;
			if (labels.level === "error") bar.bad = (bar.bad ?? 0) + value;
		}
	}
	return bars;
}

export function LogsPage({ search }: { search: LogSearch }) {
	const go = useNavigate();
	const change = (next: LogSearch) => go({ to: "/panels/logs", search: next, replace: true });
	const minutes = search.last ?? 60;
	const [limit, setLimit] = useState(PAGE);
	const filter: LogFilter = { q: search.q, level: search.bad ? "error" : undefined };
	// A panel reads them from where many apps keep theirs.
	const inPanel = !!useAbout().data?.ticketsFrom;
	const every = search.live ? (inPanel ? 5_000 : 2_000) : 15_000;
	const lines = useQuery(observe.logs(filter, minutes * 60, limit, every));
	const span = spanOf(minutes, 45);
	const counts = useQuery(observe.logCount({ ...filter, by: "level" }, span, false, search.live && !inPanel ? 5_000 : 15_000));
	const { start, end } = rangeOf(span);
	const bars = barsOf(counts.data ?? [], start, end, span.step);
	const wider = RANGES.find((one) => Number(one.value) > minutes);
	const week = minutes < 10_080;

	return (
		<Page label="Logs">
			<Header title={t("Painéis")} />
			<div className="page-body scr">
				<BoardBar at="/panels/logs">
					<Find value={search.q ?? ""} onChange={(q) => change({ ...search, q: q || undefined })} />
					<Range value={minutes} onChange={(last) => change({ ...search, last })} />
					<Button variant="secondary" icon={search.live ? "pause" : "play"} selected={search.live} onClick={() => change({ ...search, live: search.live ? undefined : true })}>
						{t("Ao vivo")}
					</Button>
					<Button variant="secondary" icon="filter" selected={search.bad} onClick={() => change({ ...search, bad: search.bad ? undefined : true })}>
						{t("Só erros")}
					</Button>
				</BoardBar>
				{lines.isError && !lines.data ? (
					<Missing what="logs" error={lines.error} retry={lines.refetch} />
				) : lines.isPending ? (
					<Loading />
				) : lines.data?.length ? (
					<>
						<section className="gp runs-list" style={{ opacity: lines.isPlaceholderData ? 0.6 : 1 }}>
							<div style={{ padding: "18px 20px 8px" }}>
								<Columns
									label={t("Linhas no tempo")}
									bars={bars}
									say={({ value, bad }) => `${count(value)} ${value === 1 ? t("linha") : t("linhas")}${bad ? t(", {count} com erro", { count: count(bad) }) : ""}`}
								/>
							</div>
							<LogLines label="Logs" lines={lines.data} days={minutes > 1440} />
						</section>
						{lines.data.length >= limit && limit < MOST && (
							<div style={{ display: "grid", justifyItems: "center" }}>
								<Button onClick={() => setLimit(MOST)}>{t("Mais")}</Button>
							</div>
						)}
					</>
				) : (
					<div className="page-mid">
						<Empty
							shape="bbb"
							title={search.q ? t("Nenhuma linha com “{q}”", { q: search.q }) : search.bad ? t("Nenhum erro") : t("Nenhuma linha ainda")}
							action={
								wider && (
									<Button variant="secondary" onClick={() => change({ ...search, last: week ? 10_080 : 43_200 })}>
										{week ? t("Buscar em 7 dias") : t("Buscar em 30 dias")}
									</Button>
								)
							}
						/>
					</div>
				)}
			</div>
		</Page>
	);
}

/** The search waits for the typing to stop. */
function Find({ value, onChange }: { value: string; onChange: (value: string) => void }) {
	const [text, setText] = useState(value);
	const tell = useRef(onChange);
	tell.current = onChange;
	useEffect(() => setText(value), [value]);
	useEffect(() => {
		if (text.trim() === value) return;
		const due = setTimeout(() => tell.current(text.trim()), 300);
		return () => clearTimeout(due);
	}, [text, value]);
	return <Search value={text} onChange={setText} placeholder={t("Buscar no texto")} />;
}

function Loading() {
	return (
		<section className="gp runs-list" aria-busy="true">
			<div style={{ height: 78 }} />
			{[260, 190, 320, 150, 280, 210, 240, 170].map((width) => (
				<div key={width} className="tr" style={{ gridTemplateColumns: "130px 150px 120px 1fr", minHeight: 52 }}>
					<Skeleton width={90} />
					<Skeleton width={100} />
					<Skeleton width={60} />
					<Skeleton width={width} />
				</div>
			))}
		</section>
	);
}
