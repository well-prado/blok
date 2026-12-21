import { DashboardView } from "@/components/obsboard/DashboardView";
import { fetchDashboard } from "@/lib/dashboard/api";
import { useQuery } from "@tanstack/react-query";
import { Link, createFileRoute } from "@tanstack/react-router";
import { ChevronLeft, Loader2 } from "lucide-react";

export const Route = createFileRoute("/dashboards_/$name")({
	component: FileDashboardPage,
});

/** A dashboard from the app's `dashboards/<name>.json` (CLOUD-12). */
function FileDashboardPage() {
	const { name } = Route.useParams();
	const query = useQuery({ queryKey: ["file-dashboard", name], queryFn: () => fetchDashboard(name), retry: false });
	return (
		<div className="flex h-full flex-col">
			<div className="flex shrink-0 items-center gap-2 border-b border-line px-4 py-3">
				<Link to="/dashboards" aria-label="All dashboards" className="focus-ring rounded-md p-1 text-ink-dimmed hover:bg-hover">
					<ChevronLeft className="h-4 w-4" />
				</Link>
				<h1 className="text-sm font-semibold text-ink-strong">{query.data?.title ?? name}</h1>
				{query.data?.description && <p className="truncate text-xs text-ink-muted">{query.data.description}</p>}
				<code className="ml-auto text-xs text-ink-muted">dashboards/{name}.json</code>
			</div>
			{query.isPending && (
				<div className="flex flex-1 items-center justify-center">
					<Loader2 aria-label="Loading" className="h-5 w-5 animate-spin text-ink-muted" />
				</div>
			)}
			{query.isError && (
				<p role="alert" className="m-4 rounded-md bg-status-failed/10 p-3 text-sm text-status-failed-ink">
					{String(query.error instanceof Error ? query.error.message : query.error)}
				</p>
			)}
			{query.data && (
				<div className="min-h-0 flex-1">
					<DashboardView key={name} dashboard={query.data} />
				</div>
			)}
		</div>
	);
}
