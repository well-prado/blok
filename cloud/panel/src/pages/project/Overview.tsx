import { useQuery } from "@tanstack/react-query";
import { ErrorState, ProjectTile } from "@/components/bits";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import type { DeploySummary, Project } from "@/lib/api";
import { ago, clock, PLAN_NAME, regionName, usd } from "@/lib/format";
import { useApi } from "@/lib/hooks";
import { Link, navigate } from "@/lib/router";
import { deployDot, KIND } from "./Deployments";

export function OverviewTab({ p }: { p: Project }) {
	const api = useApi();
	const usage = useQuery({ queryKey: ["usage", p.id], queryFn: () => api.usage(p.id) });
	const wakes = useQuery({ queryKey: ["wakes", p.id], queryFn: () => api.wakes(p.id, 3) });
	const deps = useQuery({ queryKey: ["deploys", p.id], queryFn: () => api.deploys(p.id) });
	const cur = deps.data?.find((d) => d.id === p.current_deploy_id);
	const hib = p.plan === "hibernate";

	return (
		<>
			<section className="flex flex-wrap overflow-hidden rounded-[14px] bg-white card-ring">
				<ProjectTile className="min-h-[240px] flex-[1_1_340px] justify-center" triggers={p.triggers} />
				<dl className="grid flex-[1.3_1_380px] grid-cols-2 content-center gap-x-5 gap-y-[18px] p-6">
					<div className="col-span-2">
						<dt className="text-[13px] text-muted-foreground">Production</dt>
						{cur ? (
							<dd>
								<Link to={`/deploys/${cur.id}`} className="mt-0.5 block text-[17px] font-semibold hover:underline">
									{cur.message}
								</Link>
								<span className="mt-0.5 block text-[13px] text-muted-foreground">
									<span className="font-mono">{cur.sha}</span>
									{cur.branch && ` on ${cur.branch}`} · deploy #{cur.n} · {ago(cur.created_at)}
								</span>
							</dd>
						) : (
							<dd className="mt-0.5 text-[17px] font-semibold">Nothing live yet</dd>
						)}
					</div>
					<Item k="Plan" v={PLAN_NAME[p.plan]} />
					<Item k="Region" v={regionName(p.region)} />
					<Item k="Repository" v={`${p.repo}${p.root_dir ? ` · ${p.root_dir}` : ""}`} />
					<Item
						k="Database"
						v={p.database ? `Postgres · ${p.database.migrations} ${p.database.migrations === 1 ? "migration" : "migrations"}` : "None"}
					/>
				</dl>
			</section>

			<section aria-label="Usage" className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,200px),1fr))] gap-3.5">
				{usage.isPending ? (
					[0, 1, 2].map((i) => <Skeleton key={i} className="h-[98px] rounded-[14px]" />)
				) : (
					// Usage is not measured yet on every control plane: a missing number shows a dash, not an error.
					<>
						<Stat
							k="Cost this month"
							v={usage.data?.month_usd != null ? usd(usage.data.month_usd) : "—"}
							sub={hib ? "You pay only while it's awake" : "An estimate, billed per second"}
						/>
						{hib ? (
							<Stat
								k="Awake"
								v={usage.data?.awake_hours != null ? `${usage.data.awake_hours} h` : "—"}
								sub="Asleep the rest of the time"
							/>
						) : (
							<Stat k="Replicas" v={String(p.replicas ?? 1)} sub="Always up, never sleeps" />
						)}
						<Stat
							k="Requests"
							v={usage.data?.requests != null ? usage.data.requests.toLocaleString("en-US") : "—"}
							sub="$0.40 per million"
						/>
					</>
				)}
			</section>

			<div className="flex flex-wrap items-start gap-5">
				<section className="flex-[1_1_320px] overflow-hidden rounded-[14px] bg-white card-ring">
					<div className="px-[18px] pb-1.5 pt-4">
						<h2 className="text-base font-semibold">{hib ? "Wakes by itself" : "Coming up"}</h2>
						<p className="mt-0.5 text-[13px] text-muted-foreground">
							{hib ? "Crons and waiting runs wake the app, even while it sleeps." : "The next crons and waiting runs."}
						</p>
					</div>
					{wakes.isPending ? (
						<Rows />
					) : wakes.isError ? (
						<ErrorState className="m-3" error={wakes.error} retry={() => wakes.refetch()} />
					) : wakes.data.length === 0 ? (
						<p className="border-t border-[#f0f0f0] px-[18px] py-3 text-muted-foreground">No crons or waiting runs.</p>
					) : (
						<ul>
							{wakes.data.map((w) => (
								<li key={`${w.at}${w.target}`} className="flex items-center gap-3.5 border-t border-[#f0f0f0] px-[18px] py-3">
									<span className="w-12 flex-none font-mono font-medium tabular-nums">{clock(w.at)}</span>
									<span className="min-w-0 flex-1">
										<span className="block truncate font-mono text-[13px]">{w.target}</span>
										<span className="block text-[13px] text-muted-foreground">{w.reason}</span>
									</span>
								</li>
							))}
						</ul>
					)}
				</section>

				<section className="flex-[1.4_1_420px] overflow-hidden rounded-[14px] bg-white card-ring">
					<div className="flex items-center px-[18px] pb-1.5 pt-4">
						<h2 className="text-base font-semibold">Recent deployments</h2>
						<Button variant="ghost" size="sm" className="ml-auto" onClick={() => navigate(`/projects/${p.id}/deployments`)}>
							View all
						</Button>
					</div>
					{deps.isPending ? (
						<Rows />
					) : deps.isError ? (
						<ErrorState className="m-3" error={deps.error} retry={() => deps.refetch()} />
					) : deps.data.length === 0 ? (
						<p className="border-t border-[#f0f0f0] px-[18px] py-3 text-muted-foreground">No deploys yet.</p>
					) : (
						<ul>
							{deps.data.slice(0, 3).map((d) => (
								<Recent key={d.id} d={d} />
							))}
						</ul>
					)}
				</section>
			</div>
		</>
	);
}

function Recent({ d }: { d: DeploySummary }) {
	return (
		<li className="border-t border-[#f0f0f0]">
			<Link to={`/deploys/${d.id}`} className="flex items-center gap-3 px-[18px] py-3 hover:bg-[#fafafa]">
				<span aria-hidden="true" className={`size-2 flex-none rounded-full ${deployDot(d)}`} />
				<span className="min-w-0 flex-1">
					<span className="block truncate font-medium">{d.message}</span>
					<span className="block text-[13px] text-muted-foreground">
						#{d.n} · {KIND[d.kind](d)} · <span className="font-mono">{d.sha}</span>
					</span>
				</span>
				<span className="flex-none text-[13px] text-muted-foreground">{ago(d.created_at)}</span>
			</Link>
		</li>
	);
}

function Item({ k, v }: { k: string; v: string }) {
	return (
		<div className="min-w-0">
			<dt className="text-[13px] text-muted-foreground">{k}</dt>
			<dd className="truncate font-medium">{v}</dd>
		</div>
	);
}

function Stat({ k, v, sub }: { k: string; v: string; sub: string }) {
	return (
		<div className="rounded-[14px] bg-white px-[18px] py-4 card-ring">
			<div className="text-[13px] text-muted-foreground">{k}</div>
			<div className="text-[26px] font-semibold tracking-[-0.01em]">{v}</div>
			<div className="text-[13px] text-muted-foreground">{sub}</div>
		</div>
	);
}

function Rows() {
	return (
		<div aria-busy="true" aria-label="Loading">
			{[0, 1, 2].map((i) => (
				<div key={i} className="flex gap-3 border-t border-[#f0f0f0] px-[18px] py-3">
					<Skeleton className="h-4 w-12" />
					<Skeleton className="h-4 flex-1" />
				</div>
			))}
		</div>
	);
}
