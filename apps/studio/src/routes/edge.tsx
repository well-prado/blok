import { EmptyState } from "@/components/shared/EmptyState";
import { type EdgeCertificate, type EdgeRoute, fetchEdge } from "@/lib/api";
import { formatRelativeTime } from "@/lib/formatters";
import { cn } from "@/lib/utils";
import { useQuery } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";
import { Globe, Loader2 } from "lucide-react";

/**
 * Edge — BLOK's own edge in front of the app (plan P1-7). `blok.json` "edge" makes
 * `blokctl serve` listen on :443 and :80; this page shows its routes, whether each upstream
 * answers, its certificates and when they expire, ACME, and the last configuration it refused.
 *
 * Reads /__blok/api/edge, which answers `{ enabled: false }` when no edge runs.
 */
export const Route = createFileRoute("/edge")({
	component: EdgePage,
});

function EdgePage() {
	const { data, isLoading, error } = useQuery({
		queryKey: ["edge"],
		queryFn: fetchEdge,
		refetchInterval: 10000,
	});

	if (isLoading) {
		return (
			<div className="flex items-center justify-center h-full">
				<Loader2 className="w-6 h-6 text-zinc-500 animate-spin" />
			</div>
		);
	}

	if (error || !data) {
		return (
			<div className="p-8">
				<EmptyState
					icon={<Globe className="w-10 h-10" />}
					title="Couldn't load the edge"
					description={
						<>
							The server's <code className="font-mono">/__blok/api/edge</code> endpoint didn't respond.
						</>
					}
				/>
			</div>
		);
	}

	if (!data.enabled) {
		return (
			<div className="p-8">
				<EmptyState icon={<Globe className="w-10 h-10" />} title="The edge is off" description={data.message ?? ""} />
			</div>
		);
	}

	const routes = data.routes ?? [];
	const certificates = data.certificates ?? [];
	return (
		<div className="p-6 max-w-6xl mx-auto space-y-5">
			<div>
				<h1 className="text-2xl font-medium font-display italic tracking-tight text-zinc-100">Edge</h1>
				<p className="text-sm text-zinc-500 mt-1">
					https {data.listen?.https ?? "off"} · http {data.listen?.http ?? "off"} · loaded{" "}
					{data.loadedAt ? formatRelativeTime(Date.parse(data.loadedAt)) : "-"}
				</p>
			</div>

			{data.lastError && (
				<div className="rounded-lg border border-status-failed/40 bg-status-failed/10 px-4 py-3 text-sm text-zinc-100">
					<span className="font-medium">Refused configuration</span> ({formatRelativeTime(Date.parse(data.lastError.at))}, the
					previous one keeps serving): <span className="font-mono text-[12px]">{data.lastError.message}</span>
				</div>
			)}

			<Section title="Routes">
				<thead className="bg-canvas/60">
					<tr>
						<Th>Hosts</Th>
						<Th>Upstreams</Th>
						<Th className="w-[200px]">Static</Th>
						<Th className="w-[120px] text-right">Max body</Th>
					</tr>
				</thead>
				<tbody>
					{routes.map((r) => (
						<RouteRow key={r.hosts.join(",")} route={r} />
					))}
				</tbody>
			</Section>

			<Section title="Certificates">
				<thead className="bg-canvas/60">
					<tr>
						<Th>Hosts</Th>
						<Th>File</Th>
						<Th className="w-[200px]">Expires</Th>
					</tr>
				</thead>
				<tbody>
					{certificates.map((c) => (
						<CertRow key={c.file} cert={c} />
					))}
					{certificates.length === 0 && (
						<tr className="border-t border-zinc-800">
							<td colSpan={3} className="px-3 py-2.5 text-zinc-500">
								No certificate files.
							</td>
						</tr>
					)}
				</tbody>
			</Section>

			{(data.uncoveredHosts?.length ?? 0) > 0 && (
				<p className="text-sm text-status-running">
					No certificate covers {data.uncoveredHosts?.join(", ")}: TLS handshakes for them fail.
				</p>
			)}
			{data.acme && (
				<p className="text-sm text-zinc-400">
					ACME: {data.acme.email} at <span className="font-mono text-[12px]">{data.acme.directory}</span>
					{data.acme.running ? " (running)" : ` (${data.acme.message ?? "not running"})`}
				</p>
			)}
		</div>
	);
}

function Section({ title, children }: { title: string; children: React.ReactNode }) {
	return (
		<div className="space-y-2">
			<h2 className="text-sm font-semibold text-zinc-300">{title}</h2>
			<div className="rounded-lg border border-zinc-800 bg-overlay overflow-hidden">
				<table className="w-full text-sm">{children}</table>
			</div>
		</div>
	);
}

function RouteRow({ route }: { route: EdgeRoute }) {
	return (
		<tr className="border-t border-zinc-800 hover:bg-hover transition-colors align-top">
			<td className="px-3 py-2.5 font-mono text-[12px] text-zinc-100">{route.hosts.join(", ")}</td>
			<td className="px-3 py-2.5">
				<div className="flex flex-col gap-1">
					{route.upstreams.map((u) => (
						<span key={u.address} className="flex items-center gap-2 font-mono text-[12px] text-zinc-300">
							<span
								className={cn(
									"inline-block w-2 h-2 rounded-full",
									u.reachable && !u.resting ? "bg-blok-green-500" : "bg-status-failed",
								)}
								title={u.reachable ? (u.resting ? "resting after a refused connection" : "answering") : "not answering"}
							/>
							{u.address}
						</span>
					))}
				</div>
			</td>
			<td className="px-3 py-2.5 font-mono text-[11px] text-zinc-500">{route.static ?? "-"}</td>
			<td className="px-3 py-2.5 font-mono text-[12px] text-zinc-300 text-right">
				{route.maxRequestBody ?? "-"}
			</td>
		</tr>
	);
}

function CertRow({ cert }: { cert: EdgeCertificate }) {
	return (
		<tr className="border-t border-zinc-800 hover:bg-hover transition-colors">
			<td className="px-3 py-2.5 font-mono text-[12px] text-zinc-100">{cert.hosts.join(", ")}</td>
			<td className="px-3 py-2.5 font-mono text-[11px] text-zinc-500">{cert.file}</td>
			<td className={cn("px-3 py-2.5 font-mono text-[12px]", cert.expiresSoon ? "text-status-failed" : "text-zinc-300")}>
				{cert.notAfter ? `${cert.notAfter.slice(0, 10)} (${cert.daysLeft} days)` : "unknown"}
			</td>
		</tr>
	);
}

function Th({ children, className }: { children: React.ReactNode; className?: string }) {
	return (
		<th
			className={cn(
				"text-left text-[10px] uppercase tracking-[0.06em] text-zinc-500 font-semibold px-3 py-2",
				className,
			)}
		>
			{children}
		</th>
	);
}
