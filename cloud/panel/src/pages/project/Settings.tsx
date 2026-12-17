import { type UseQueryResult, useMutation, useQueryClient } from "@tanstack/react-query";
import { Loader2, Trash2 } from "lucide-react";
import { type ClipboardEvent, type FormEvent, type ReactNode, useState } from "react";
import { CopyButton, ErrorState, PlanPicker } from "@/components/bits";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import type { Domain, EnvKind, PendingPatch, Plan, Project, Settings } from "@/lib/api";
import { host, regionName } from "@/lib/format";
import { useApi } from "@/lib/hooks";
import { fillRows, parsePasted } from "@/lib/paste";
import { navigate } from "@/lib/router";
import { cn } from "@/lib/utils";
import { ConnectionCard } from "../NewProject";

export function SettingsTab({ p, settings }: { p: Project; settings: UseQueryResult<Settings> }) {
	const api = useApi();
	const qc = useQueryClient();
	const stage = useMutation({
		mutationFn: (patch: PendingPatch) => api.patchPending(p.id, patch),
		// On 409 pending_changed too: show what is staged now, the message says to try again.
		onSettled: () => {
			qc.invalidateQueries({ queryKey: ["settings", p.id] });
			qc.invalidateQueries({ queryKey: ["project", p.id] });
		},
	});

	if (settings.isPending)
		return (
			<div aria-busy="true" aria-label="Loading settings" className="flex flex-col gap-5">
				{[160, 140, 220].map((h) => (
					<Skeleton key={h} className="rounded-[14px]" style={{ height: h }} />
				))}
			</div>
		);
	if (settings.isError) return <ErrorState error={settings.error} retry={() => settings.refetch()} />;
	const s = settings.data;
	const plan = s.pending?.plan ?? s.plan;
	// The API refuses a plan change once deployed (plan_change_unsupported).
	const planLocked = !!p.current_deploy_id;

	return (
		<>
			{stage.isError && <ErrorState error={stage.error} />}
			<Card
				title="Plan"
				sub={
					planLocked
						? "Set when the project was created. To use the other plan, create a new project from the same repository."
						: "You can switch at any time. It takes effect on the next deploy."
				}
			>
				<PlanPicker value={plan} onChange={(next: Plan) => stage.mutate({ plan: next })} detailed disabled={planLocked} />
			</Card>

			<Domains p={p} s={s} onAlwaysOn={planLocked ? undefined : () => stage.mutate({ plan: "always_on" })} />

			<Variables s={s} stage={(env) => stage.mutate({ env })} busy={stage.isPending} />

			{s.connections.length > 0 && (
				<Card title="Connections" sub="Secrets your nodes read through connections are stored encrypted and never shown again.">
					<ul className="flex flex-col gap-2">
						{s.connections.map((c) => (
							<Connection
								key={c.name}
								c={c}
								staged={!!s.pending?.connections && c.name in s.pending.connections}
								stage={(fields) => stage.mutateAsync({ connections: { [c.name]: fields } })}
							/>
						))}
					</ul>
				</Card>
			)}

			<Card title="Database">
				{p.database ? (
					<>
						<p className="text-[#404040]">
							Postgres database <b className="font-mono font-medium">{p.database.name}</b> with its own role, in{" "}
							{regionName(p.region)}. The app gets it as the <span className="font-mono text-[13px]">DATABASE_URL</span> secret.
						</p>
						<p className="text-[13px] text-muted-foreground">
							{p.database.migrations} {p.database.migrations === 1 ? "migration" : "migrations"} applied
							{p.database.last_migration && (
								<>
									{" "}
									· last <span className="font-mono">{p.database.last_migration}</span>
								</>
							)}
						</p>
					</>
				) : (
					<p className="text-muted-foreground">The database is created with the first deploy.</p>
				)}
			</Card>

			<DeleteProject p={p} />
		</>
	);
}

function Card({ title, sub, children, danger }: { title: string; sub?: string; children: ReactNode; danger?: boolean }) {
	const id = `h-${title.toLowerCase().replace(/\W+/g, "-")}`;
	return (
		<section
			aria-labelledby={id}
			className={cn(
				"flex flex-col gap-3.5 rounded-[14px] bg-white p-[22px]",
				danger ? "shadow-[0_0_0_1px_#fecaca]" : "card-ring",
			)}
		>
			<div>
				<h2 id={id} className={cn("text-base font-semibold", danger && "text-[#b91c1c]")}>
					{title}
				</h2>
				{sub && <p className="mt-0.5 text-[13px] text-muted-foreground">{sub}</p>}
			</div>
			{children}
		</section>
	);
}

const DOMAIN_STATUS: Record<Domain["status"], { text: string; color: string }> = {
	pending_dns: { text: "Add the DNS records below", color: "text-[#b45309]" },
	verifying: { text: "Verifying the records…", color: "text-[#1d4ed8]" },
	issuing: { text: "Issuing the certificate…", color: "text-[#1d4ed8]" },
	active: { text: "Active · HTTPS", color: "text-[#15803d]" },
	failed: { text: "Failed", color: "text-[#b91c1c]" },
};

function Domains({ p, s, onAlwaysOn }: { p: Project; s: Settings; onAlwaysOn?: () => void }) {
	const api = useApi();
	const qc = useQueryClient();
	const [draft, setDraft] = useState("");
	const refresh = () => qc.invalidateQueries({ queryKey: ["settings", p.id] });
	const add = useMutation({
		mutationFn: (h: string) => api.addDomain(p.id, h),
		onSuccess: () => {
			setDraft("");
			refresh();
		},
	});
	const verify = useMutation({ mutationFn: (h: string) => api.verifyDomain(p.id, h), onSuccess: refresh });
	const remove = useMutation({ mutationFn: (h: string) => api.removeDomain(p.id, h), onSuccess: refresh });
	const submit = (e: FormEvent) => {
		e.preventDefault();
		const h = draft.trim().toLowerCase();
		if (h) add.mutate(h);
	};
	const err = add.error ?? verify.error ?? remove.error;

	return (
		<Card title="Domains">
			<div className="flex items-center gap-2.5 rounded-[10px] bg-[#fafafa] px-3.5 py-3">
				<span className="min-w-0 flex-1 font-mono text-[13px] [overflow-wrap:anywhere]">{host(p.url)}</span>
				<span className="flex-none text-[13px] text-muted-foreground">Included · HTTPS</span>
			</div>
			{s.plan === "always_on" && s.pending?.plan === "hibernate" && s.domains.length > 0 && (
				<p className="text-[13px] text-[#b45309]">
					Hibernate has no custom domains: {s.domains.map((d) => d.host).join(", ")} stop answering after the next deploy.
				</p>
			)}
			{s.domains.map((d) => (
				<div key={d.host} className="flex flex-col gap-3 rounded-[10px] bg-[#fafafa] px-3.5 py-3">
					<div className="flex flex-wrap items-center gap-2.5">
						<span className="min-w-0 flex-1 font-mono text-[13px] [overflow-wrap:anywhere]">{d.host}</span>
						<span role="status" className={cn("flex items-center gap-1.5 text-[13px]", DOMAIN_STATUS[d.status].color)}>
							{(d.status === "verifying" || d.status === "issuing") && (
								<Loader2 aria-hidden="true" className="size-3.5 animate-spin" />
							)}
							{DOMAIN_STATUS[d.status].text}
							{d.status === "failed" && d.error ? `: ${d.error}` : ""}
						</span>
						{(d.status === "pending_dns" || d.status === "failed") && (
							<Button size="sm" onClick={() => verify.mutate(d.host)} disabled={verify.isPending}>
								{verify.isPending && verify.variables === d.host && <Loader2 aria-hidden="true" className="animate-spin" />}
								Verify
							</Button>
						)}
						<Button
							variant="ghost"
							size="sm"
							aria-label={`Remove ${d.host}`}
							onClick={() => remove.mutate(d.host)}
							disabled={remove.isPending}
						>
							<Trash2 aria-hidden="true" />
						</Button>
					</div>
					{d.status !== "active" && (
						<table className="w-full table-fixed border-collapse text-[13px]">
							<caption className="sr-only">DNS records for {d.host}</caption>
							<thead className="text-left text-muted-foreground">
								<tr>
									<th scope="col" className="w-16 pb-1 font-medium">
										Type
									</th>
									<th scope="col" className="pb-1 font-medium">
										Name
									</th>
									<th scope="col" className="pb-1 font-medium">
										Value
									</th>
								</tr>
							</thead>
							<tbody className="font-mono">
								{(
									[
										["CNAME", d.cname.name, d.cname.value],
										["TXT", d.txt.name, d.txt.value],
									] as const
								).map(([type, name, value]) => (
									<tr key={type} className="border-t border-[#ebebeb] align-middle">
										<td className="py-2 font-sans font-medium">{type}</td>
										<td className="py-2 pr-2">
											<span className="flex items-center gap-1.5">
												<span className="min-w-0 truncate" title={name}>
													{name}
												</span>
												<CopyButton text={name} label={`${type} name`} />
											</span>
										</td>
										<td className="py-2">
											<span className="flex items-center gap-1.5">
												<span className="min-w-0 truncate" title={value}>
													{value}
												</span>
												<CopyButton text={value} label={`${type} value`} />
											</span>
										</td>
									</tr>
								))}
							</tbody>
						</table>
					)}
				</div>
			))}
			{s.plan === "hibernate" ? (
				<div className="flex flex-wrap items-center gap-3 rounded-[10px] p-3.5 shadow-[0_0_0_1px_#ebebeb]">
					{s.pending?.plan === "always_on" ? (
						<span className="text-[#404040]">
							Always-on goes live with the next deploy. Add your domain after it.
						</span>
					) : (
						<>
							<span className="flex-[1_1_260px] text-[#404040]">
								Your own domain needs <b className="font-semibold">Always-on</b>. Hibernate apps run on a tier without custom
								domains.
							</span>
							{onAlwaysOn && (
								<Button variant="outline" onClick={onAlwaysOn}>
									Switch to Always-on
								</Button>
							)}
						</>
					)}
				</div>
			) : (
				<form onSubmit={submit} className="flex gap-2">
					<label htmlFor="dom" className="sr-only">
						Domain
					</label>
					<Input
						id="dom"
						placeholder="app.example.com"
						value={draft}
						onChange={(e) => setDraft(e.target.value)}
						autoCapitalize="none"
						spellCheck={false}
					/>
					<Button type="submit" size="lg" aria-label="Add domain" disabled={!draft.trim() || add.isPending}>
						{add.isPending && <Loader2 aria-hidden="true" className="animate-spin" />}
						Add
					</Button>
				</form>
			)}
			{err && (
				<p role="alert" className="text-[13px] text-[#b91c1c]">
					{(err as Error).message}
				</p>
			)}
		</Card>
	);
}

const KIND_LABEL: Record<EnvKind, string> = { variable: "Variable", public: "Public", secret: "Secret" };
const kindFor = (key: string, secret: boolean): EnvKind =>
	secret ? "secret" : key.startsWith("BLOK_PUBLIC_") ? "public" : "variable";
const keyOf = (v: string) => v.toUpperCase().replace(/[^A-Z0-9_]/g, "_");

function Variables({
	s,
	stage,
	busy,
}: {
	s: Settings;
	stage: (env: NonNullable<PendingPatch["env"]>) => void;
	busy: boolean;
}) {
	const [k, setK] = useState("");
	const [v, setV] = useState("");
	const [secret, setSecret] = useState(false);
	const staged = s.pending?.env ?? [];
	const change = (key: string) => staged.find((c) => c.key === key);
	// A secret comes back as { set: true } with no value: it shows as dots.
	const rows = [
		...s.env.map((e) => {
			const c = change(e.key);
			return { key: e.key, kind: e.kind, value: e.value ?? null, state: c ? (c.remove ? "removed" : "changed") : "live" };
		}),
		...staged
			.flatMap((c) =>
				c.remove || s.env.some((e) => e.key === c.key)
					? []
					: [{ key: c.key, kind: c.kind ?? ("variable" as EnvKind), value: c.value ?? null, state: "new" }],
			),
	];
	const add = (e: FormEvent) => {
		e.preventDefault();
		if (!k) return;
		stage([{ key: k, kind: kindFor(k, secret), value: v }]);
		setK("");
		setV("");
		setSecret(false);
	};
	const paste = (e: ClipboardEvent) => {
		const text = e.clipboardData.getData("text");
		const parsed = text.includes("\n") || text.trim().startsWith("{") ? parsePasted(text) : null;
		if (!parsed) return;
		e.preventDefault();
		stage(
			Object.entries(parsed)
				.filter(([, val]) => val === null || typeof val !== "object")
				.map(([key, val]) => ({ key: keyOf(key), kind: kindFor(keyOf(key), secret), value: String(val ?? "") })),
		);
	};

	return (
		<Card title="Environment variables" sub="Paste .env lines into the name field to add them all. Changes go live with the next deploy.">
			{rows.length === 0 && <p className="text-muted-foreground">No variables yet.</p>}
			{rows.map((r) => (
				<div key={r.key} className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto_auto] items-center gap-2">
					<span
						className={cn(
							"truncate rounded-[10px] bg-[#fafafa] px-3 py-[11px] font-mono text-[13px]",
							r.state === "removed" && "line-through opacity-60",
						)}
					>
						{r.key}
					</span>
					<span
						className={cn(
							"truncate rounded-[10px] bg-[#fafafa] px-3 py-[11px]",
							r.value === null && "text-muted-foreground",
							r.state === "removed" && "line-through opacity-60",
						)}
					>
						{r.value ?? "••••••••••••"}
					</span>
					<span className={cn("w-[104px] text-[13px]", r.state === "live" ? "text-muted-foreground" : "text-[#b45309]")}>
						{r.state === "live" ? KIND_LABEL[r.kind] : r.state === "removed" ? "Removed on deploy" : "Not deployed"}
					</span>
					<Button
						variant="ghost"
						size="sm"
						aria-label={`Remove ${r.key}`}
						disabled={busy || r.state === "removed"}
						onClick={() => stage([{ key: r.key, remove: true }])}
					>
						<Trash2 aria-hidden="true" />
					</Button>
				</div>
			))}
			<form onSubmit={add} className="grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto_auto] items-center gap-2">
				<Input
					aria-label="New variable name"
					placeholder="NAME"
					value={k}
					onChange={(e) => setK(keyOf(e.target.value))}
					onPaste={paste}
					className="font-mono text-sm"
				/>
				<Input
					aria-label="New variable value"
					placeholder="Value"
					type={secret ? "password" : "text"}
					value={v}
					onChange={(e) => setV(e.target.value)}
					onPaste={paste}
				/>
				<label className="flex w-[104px] items-center gap-1.5 text-[13px] text-[#525252]">
					<input type="checkbox" checked={secret} onChange={(e) => setSecret(e.target.checked)} className="size-4 accent-[#0a0a0a]" />
					Secret
				</label>
				<Button type="submit" variant="outline" size="lg" aria-label="Add variable" disabled={!k || busy}>
					Add
				</Button>
			</form>
		</Card>
	);
}

function Connection({
	c,
	staged,
	stage,
}: {
	c: Settings["connections"][number];
	staged: boolean;
	stage: (fields: Record<string, string>) => Promise<unknown>;
}) {
	const [rows, setRows] = useState<[string, string][] | null>(null);
	const save = async () => {
		if (!rows) return;
		await stage(Object.fromEntries(rows.filter(([key]) => key.trim())));
		setRows(null);
	};
	return (
		<li className="flex flex-col gap-2 rounded-[10px] bg-[#fafafa] px-3.5 py-3">
			<div className="flex flex-wrap items-center gap-2.5">
				<span className="font-mono text-[13px] font-medium">{c.name}</span>
				{c.provider && c.provider !== c.name && <span className="text-[13px] text-muted-foreground">{c.provider}</span>}
				<span className="min-w-0 flex-1 truncate text-[13px] text-muted-foreground">
					{c.fields.length ? c.fields.join(", ") : "no fields"}
				</span>
				{staged && <span className="text-[13px] text-[#b45309]">Not deployed</span>}
				{!rows && (
					<Button
						variant="outline"
						size="sm"
						onClick={() => setRows(c.fields.length ? c.fields.map((f): [string, string] => [f, ""]) : [["", ""]])}
					>
						Replace values
					</Button>
				)}
			</div>
			{rows && (
				<div
					onPaste={(e) => {
						const text = e.clipboardData.getData("text");
						const parsed = text.includes("\n") || text.trim().startsWith("{") ? parsePasted(text) : null;
						if (!parsed) return;
						e.preventDefault();
						setRows(fillRows(rows, parsed));
					}}
					className="flex flex-col gap-2"
				>
					<ConnectionCard name={c.name} provider={c.provider ?? c.name} rows={rows} onChange={setRows} bare />
					<div className="flex gap-2">
						<Button size="sm" onClick={save}>
							Stage
						</Button>
						<Button variant="ghost" size="sm" onClick={() => setRows(null)}>
							Cancel
						</Button>
					</div>
				</div>
			)}
		</li>
	);
}

function DeleteProject({ p }: { p: Project }) {
	const api = useApi();
	const qc = useQueryClient();
	const [typed, setTyped] = useState("");
	const ok = typed === p.name;
	const del = useMutation({
		mutationFn: () => api.deleteProject(p.id, typed),
		onSuccess: () => {
			qc.invalidateQueries({ queryKey: ["projects"] });
			navigate("/");
		},
	});
	return (
		<Card title="Delete project" sub="Removes the app, its database and its deploys. This can't be undone." danger>
			<form
				className="flex flex-wrap gap-2"
				onSubmit={(e) => {
					e.preventDefault();
					if (ok) del.mutate();
				}}
			>
				<label htmlFor="del" className="sr-only">
					Type {p.name} to confirm
				</label>
				<Input
					id="del"
					placeholder={`Type ${p.name} to confirm`}
					value={typed}
					onChange={(e) => setTyped(e.target.value)}
					className="w-auto flex-[1_1_240px]"
					autoComplete="off"
				/>
				<Button type="submit" variant="destructive" size="lg" disabled={!ok || del.isPending}>
					{del.isPending && <Loader2 aria-hidden="true" className="animate-spin" />}
					Delete
				</Button>
			</form>
			{del.isError && (
				<p role="alert" className="text-[13px] text-[#b91c1c]">
					{(del.error as Error).message}
				</p>
			)}
		</Card>
	);
}
