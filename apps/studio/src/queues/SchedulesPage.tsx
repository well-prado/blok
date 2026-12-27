import { useQueries, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { queries } from "@/api/hooks";
import { DayLine, Empty, Mono, Skeleton } from "@/ds";
import { useNow } from "@/lib/clock";
import { duration, moment } from "@/lib/format";
import { LOCALE, t } from "@/lib/lang";
import { split } from "@/lib/names";
import { schedule as inWords } from "@/lib/triggers";
import { Trouble } from "@/shell/Page";
import { type Schedule, clockRuns, useSchedules } from "./api";
import { DAY, clock, elsewhere, isBand, marksOf, midnight } from "./day";
import { Places } from "./Places";

const HOURS = [0, 3, 6, 9, 12, 15, 18, 21];
const TODAY = new Intl.DateTimeFormat(LOCALE, { weekday: "long" });
const MINUTE = 60_000;

export function SchedulesPage() {
	const list = useSchedules();
	const paused = useQuery(queries.workflows()).data?.filter((one) => one.paused).map((one) => one.id) ?? [];
	const now = useNow(10_000);
	const from = midnight(now);
	const all = list.data ?? [];
	const runs = useQueries({ queries: all.map((one) => clockRuns(one.workflow, from, isBand(one) ? "failed,stuck" : undefined)) });
	return (
		<Places
			at="/schedules"
			right={
				<Mono>
					{TODAY.format(now).replace("-feira", "")}, {clock(now)}
				</Mono>
			}
		>
			{list.isError && !list.data ? (
				<Trouble error={list.error} retry={list.refetch} shape="cbb" />
			) : list.isPending ? (
				<Skeleton width="100%" height={280} radius={20} />
			) : all.length ? (
				<section className="gp runs-list">
					<div className="scr" style={{ overflowX: "auto" }}>
						<div className="qu-day">
							<div className="tr th">
								<span />
								<span className="qu-hours">
									{HOURS.map((hour) => (
										<span key={hour} className="m" style={{ left: `${(hour / 24) * 100}%` }}>
											{String(hour).padStart(2, "0")}h
										</span>
									))}
								</span>
								<span>{t("Faltam")}</span>
							</div>
							{all.map((one, index) => (
								<div key={one.workflow} className="tr">
									<span className="cut">
										<Link to="/w/$" params={{ _splat: one.workflow }} className="quiet-link qu-who">
											{split(one.workflow).name}
										</Link>
										<br />
										<span title={one.timezone}>
											<Mono color="t3" size={12.5}>
												{[inWords(one.schedule), isBand(one) ? undefined : elsewhere(one)].filter(Boolean).join(", ")}
											</Mono>
										</span>
									</span>
									<DayLine marks={marksOf(one, runs[index]?.data ?? [], from)} now={((now - from) / DAY) * 100} band={isBand(one)} />
									<Next schedule={one} now={now} paused={paused.includes(one.workflow)} />
								</div>
							))}
						</div>
					</div>
				</section>
			) : (
				<div className="page-mid">
					<Empty shape="cbb" title={t("Nada na agenda")} />
				</div>
			)}
		</Places>
	);
}

/** How long until the next time, or why there is none. */
function Next({ schedule, now, paused }: { schedule: Schedule; now: number; paused: boolean }) {
	const at = schedule.next.find((one) => one.unixMs > now)?.unixMs;
	const [text, trouble, why] = paused
		? [t("pausado"), false, undefined]
		: schedule.late
			? [t("atrasado"), true, moment(schedule.late.unixMs)]
			: !schedule.started
				? [t("sem worker"), true, t("Nenhum worker cuida da agenda")]
				: at
					? [at - now < MINUTE ? "< 1 min" : duration(Math.ceil((at - now) / MINUTE) * MINUTE), false, moment(at)]
					: ["", false, undefined];
	return (
		<span title={why as string | undefined}>
			<Mono color={trouble ? "rtxt" : "t2"}>{text}</Mono>
		</span>
	);
}
