import { CopyButton } from "@/components/primitives/CopyButton";
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/primitives/Dialog";
import { type GrafanaImportResult, dashboardFileName, importGrafana } from "@/lib/grafanaImport";
import { useMemo, useState } from "react";

/** Converts pasted Grafana JSON and shows the BLOK dashboard to save into `dashboards/`. */
export function ImportGrafanaDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
	const [source, setSource] = useState("");
	const converted = useMemo((): { result?: GrafanaImportResult; error?: string } => {
		if (source.trim() === "") return {};
		try {
			return { result: importGrafana(JSON.parse(source)) };
		} catch (e) {
			return { error: e instanceof Error ? e.message : String(e) };
		}
	}, [source]);
	const output = converted.result ? `${JSON.stringify(converted.result.dashboard, null, 2)}\n` : "";
	const fileName = converted.result ? `dashboards/${dashboardFileName(converted.result.dashboard.title)}` : "";

	return (
		<Dialog open={open} onOpenChange={onOpenChange}>
			<DialogContent className="max-w-4xl">
				<DialogHeader>
					<DialogTitle>Import Grafana JSON</DialogTitle>
					<DialogDescription>
						Paste a Grafana dashboard (Share → Export → JSON). Studio converts it; save the result in your app as {fileName || "dashboards/<name>.json"}, or run <code>blokctl obs import-grafana &lt;file&gt;</code>.
					</DialogDescription>
				</DialogHeader>
				<DialogBody className="grid gap-3 md:grid-cols-2">
					<label className="flex flex-col gap-1 text-xs text-ink-muted">
						Grafana JSON
						<textarea
							className="focus-ring h-80 resize-none rounded-md border border-line bg-control p-2 font-mono text-[11px] text-ink"
							value={source}
							onChange={(e) => setSource(e.target.value)}
							spellCheck={false}
						/>
						<input
							type="file"
							accept="application/json,.json"
							className="text-xs"
							aria-label="Grafana JSON file"
							onChange={async (e) => {
								const file = e.target.files?.[0];
								if (file) setSource(await file.text());
							}}
						/>
					</label>
					<div className="flex min-w-0 flex-col gap-1 text-xs text-ink-muted">
						<span className="flex items-center justify-between">
							BLOK dashboard {fileName && <code className="text-ink-dimmed">{fileName}</code>}
							{output && <CopyButton value={output} />}
						</span>
						{converted.error ? (
							<p role="alert" className="rounded-md bg-status-failed/10 p-2 text-status-failed-ink">
								{converted.error}
							</p>
						) : (
							<pre className="h-80 overflow-auto rounded-md border border-line bg-raised p-2 font-mono text-[11px] text-ink">{output}</pre>
						)}
						{converted.result && converted.result.warnings.length > 0 && (
							<ul aria-label="Warnings" className="list-disc space-y-0.5 pl-4 text-status-paused">
								{converted.result.warnings.map((w) => (
									<li key={w}>{w}</li>
								))}
							</ul>
						)}
						{converted.result && converted.result.warnings.length === 0 && <p>Every panel converted.</p>}
					</div>
				</DialogBody>
				<DialogFooter>
					<button
						type="button"
						disabled={!output}
						onClick={() => {
							const url = URL.createObjectURL(new Blob([output], { type: "application/json" }));
							const a = document.createElement("a");
							a.href = url;
							a.download = fileName.replace(/^dashboards\//, "");
							a.click();
							URL.revokeObjectURL(url);
						}}
						className="focus-ring rounded-md bg-accent px-3 py-1.5 text-xs font-semibold text-on-accent hover:bg-accent-hover disabled:opacity-50"
					>
						Download
					</button>
				</DialogFooter>
			</DialogContent>
		</Dialog>
	);
}
