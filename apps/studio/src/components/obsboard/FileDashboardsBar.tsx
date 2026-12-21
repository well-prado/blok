import { fetchDashboardList } from "@/lib/dashboard/api";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { FileJson, Upload } from "lucide-react";
import { useState } from "react";
import { ImportGrafanaDialog } from "./ImportGrafanaDialog";

/** The app's `dashboards/*.json`, each a link to its page, and the Grafana import. */
export function FileDashboardsBar() {
	const [importing, setImporting] = useState(false);
	const list = useQuery({ queryKey: ["file-dashboards"], queryFn: fetchDashboardList, retry: false });
	return (
		<div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line bg-canvas/60 px-4 py-2 text-xs">
			<span className="font-semibold text-ink-strong">Project dashboards</span>
			{list.data?.length === 0 && (
				<span className="text-ink-muted">
					None yet: <code>blokctl obs add dashboards --backend blok</code> writes the BLOK overview.
				</span>
			)}
			{list.isError && <span className="text-ink-muted">This server does not serve dashboards/.</span>}
			{list.data?.map((d) => (
				<Link
					key={d.name}
					to="/dashboards/$name"
					params={{ name: d.name }}
					title={d.error ?? d.file}
					className="focus-ring flex items-center gap-1 rounded-md px-2 py-1 text-ink-dimmed hover:bg-hover hover:text-ink-strong"
				>
					<FileJson aria-hidden="true" className="h-3.5 w-3.5" />
					{d.title}
					{d.error && <span className="text-status-failed-ink">(invalid)</span>}
				</Link>
			))}
			<button
				type="button"
				onClick={() => setImporting(true)}
				className="focus-ring ml-auto flex items-center gap-1 rounded-md bg-control px-2 py-1 text-ink hover:bg-hover"
			>
				<Upload aria-hidden="true" className="h-3.5 w-3.5" />
				Import Grafana JSON
			</button>
			<ImportGrafanaDialog open={importing} onOpenChange={setImporting} />
		</div>
	);
}
