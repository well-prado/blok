import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowLeft, Check, ChevronRight, GitBranch, Loader2, Plus, TriangleAlert } from "lucide-react";
import { type ClipboardEvent, type ReactNode, useEffect, useState } from "react";
import { CopyButton, ErrorState, GithubIcon as Github, PlanPicker, Soon } from "@/components/bits";
import { Shell } from "@/components/Shell";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Skeleton } from "@/components/ui/skeleton";
import type { Detected, GitHubStatus, Plan, Repo } from "@/lib/api";
import { ago, rootLabel } from "@/lib/format";
import { useApi, useDebounced } from "@/lib/hooks";
import { fillRows, parsePasted, sameKey } from "@/lib/paste";
import { Link, navigate } from "@/lib/router";
import { cn } from "@/lib/utils";

const NAME_RE = /^[a-z][a-z0-9-]{1,27}[a-z0-9]$/;

export function NewProjectPage() {
	const api = useApi();
	const status = useQuery({ queryKey: ["github-status"], queryFn: () => api.githubStatus() });
	// A server-side token lists repositories without the App installed.
	const installed = !!status.data && (status.data.installations > 0 || status.data.token_fallback);
	const repos = useQuery({ queryKey: ["repos"], queryFn: () => api.repos(), enabled: installed });
	const [picked, setPicked] = useState<Repo | null>(null);
	const owner = repos.data?.[0]?.full_name.split("/")[0];

	return (
		<Shell>
			<div className="mx-auto flex max-w-[1120px] flex-col gap-6 px-[max(16px,3vw)] pb-[72px] pt-8">
				<div>
					<Link to="/" className="inline-flex items-center gap-1.5 text-[#525252] hover:text-foreground">
						<ArrowLeft aria-hidden="true" className="size-[15px]" />
						Projects
					</Link>
					<h1 className="mt-2.5 text-[28px] font-semibold leading-[1.15] tracking-[-0.02em]">New project</h1>
				</div>

				<div className="flex flex-wrap items-start gap-6">
					<div className="flex min-w-0 flex-[1_1_320px] flex-col gap-3.5">
						<section aria-label="GitHub repositories" className="overflow-hidden rounded-[14px] bg-white card-ring">
							<div className="flex items-center gap-2.5 border-b border-[#f0f0f0] px-4 py-3.5">
								<Github aria-hidden="true" className="size-[18px]" />
								<span className="font-semibold">{owner ?? "GitHub"}</span>
								{owner && <span className="ml-auto text-[13px] text-muted-foreground">GitHub</span>}
							</div>
							<RepoList
								status={status}
								repos={repos}
								picked={picked}
								onPick={setPicked}
							/>
						</section>
						<section className="flex flex-col gap-2 rounded-[14px] bg-log px-4 py-3.5 text-[#d4d4d4]">
							<span className="text-[13px] text-[#a3a3a3]">Or from your terminal</span>
							<div className="flex items-center gap-2.5">
								<code className="flex-1 font-mono text-sm text-[#f5f5f5]">
									<span className="text-[#a3a3a3]">$</span> blokctl cloud deploy
								</code>
								<CopyButton text="blokctl cloud deploy" label="the command" dark />
							</div>
						</section>
					</div>

					<section
						aria-label="Configure"
						className="flex min-w-0 flex-[1.7_1_480px] flex-col gap-5 rounded-[14px] bg-white p-6 card-ring"
					>
						{picked ? (
							<Configure key={picked.full_name} repo={picked} />
						) : (
							<div className="flex min-h-[280px] flex-col items-center justify-center gap-2 text-center text-muted-foreground">
								<p className="text-base text-foreground">Import a repository</p>
								<p className="max-w-sm">
									Pick a repository with a blok.json. BLOK Cloud reads it and fills in what the app needs.
								</p>
							</div>
						)}
					</section>
				</div>
			</div>
		</Shell>
	);
}

function RepoList({
	status,
	repos,
	picked,
	onPick,
}: {
	status: { data?: GitHubStatus; isPending: boolean; isError: boolean; error: unknown; refetch: () => unknown };
	repos: { data?: Repo[]; isPending: boolean; isError: boolean; error: unknown; refetch: () => unknown };
	picked: Repo | null;
	onPick: (r: Repo) => void;
}) {
	const api = useApi();
	const qc = useQueryClient();
	const connect = useMutation({
		mutationFn: () => api.connectGitHub(),
		onSuccess: () => qc.invalidateQueries({ queryKey: ["github-status"] }),
	});
	const install = useMutation({
		mutationFn: (url: string) => api.installGitHub(url),
		onSuccess: () => qc.invalidateQueries({ queryKey: ["github-status"] }).then(() => qc.invalidateQueries({ queryKey: ["repos"] })),
	});

	const rows = (
		<div aria-busy="true" aria-label="Loading repositories">
			{[0, 1, 2].map((i) => (
				<div key={i} className="flex items-center gap-2.5 border-t border-[#f0f0f0] px-4 py-3 first:border-0">
					<div className="flex flex-1 flex-col gap-1.5">
						<Skeleton className="h-4 w-1/2" />
						<Skeleton className="h-3 w-1/4" />
					</div>
					<Skeleton className="h-9 w-16" />
				</div>
			))}
		</div>
	);

	if (status.isPending) return rows;
	if (status.isError) return <ErrorState className="m-3" error={status.error} retry={() => status.refetch()} />;
	const s = status.data as GitHubStatus;

	if (!s.connected && !s.token_fallback)
		return (
			<Step
				text="Connect GitHub to import a repository. BLOK Cloud creates its own GitHub App on your account, in one click."
				action={
					<Button onClick={() => connect.mutate()} disabled={connect.isPending}>
						{connect.isPending ? <Loader2 className="animate-spin" aria-hidden="true" /> : <Github aria-hidden="true" />}
						Connect GitHub
					</Button>
				}
				error={connect.error}
			/>
		);
	if (!s.installations && !s.token_fallback)
		return (
			<Step
				text="The GitHub App is ready. Install it on the repositories you want to deploy; pushes to them deploy by themselves."
				action={
					<Button onClick={() => s.install_url && install.mutate(s.install_url)} disabled={!s.install_url || install.isPending}>
						{install.isPending ? <Loader2 className="animate-spin" aria-hidden="true" /> : <Github aria-hidden="true" />}
						Install on GitHub
					</Button>
				}
				error={install.error}
			/>
		);

	if (repos.isPending) return rows;
	if (repos.isError) return <ErrorState className="m-3" error={repos.error} retry={() => repos.refetch()} />;
	const list = repos.data ?? [];
	if (!list.length)
		return (
			<Step
				text="The app can see no repository yet. Give it access to one on GitHub."
				action={
					s.install_url && (
						<Button variant="outline" asChild>
							<a href={s.install_url}>Choose repositories</a>
						</Button>
					)
				}
			/>
		);

	return (
		<ul>
			{list.map((r) => {
				const on = picked?.full_name === r.full_name;
				return (
					<li
						key={r.full_name}
						className={cn("flex items-center gap-2.5 border-t border-[#f0f0f0] px-4 py-2.5 first:border-0", on && "bg-[#f0fdf4]")}
					>
						<div className="min-w-0 flex-1">
							<div className="truncate font-medium">{r.name}</div>
							<div className="text-[13px] text-muted-foreground">Pushed {ago(r.pushed_at)}</div>
						</div>
						<Button
							size="sm"
							variant={on ? "outline" : "default"}
							aria-pressed={on}
							aria-label={`${on ? "Selected" : "Import"} ${r.full_name}`}
							className={cn(on && "border-[#86efac] text-[#166534] hover:bg-white")}
							onClick={() => onPick(r)}
						>
							{on ? "Selected" : "Import"}
						</Button>
					</li>
				);
			})}
		</ul>
	);
}

function Step({ text, action, error }: { text: string; action: ReactNode; error?: unknown }) {
	return (
		<div className="flex flex-col items-start gap-3 p-4">
			<p className="text-[#404040]">{text}</p>
			{action}
			{error instanceof Error && (
				<p role="alert" className="text-[13px] text-[#b91c1c]">
					{error.message}
				</p>
			)}
		</div>
	);
}

type Rows = [string, string][];

function slug(s: string) {
	return (
		s
			.toLowerCase()
			.replace(/[^a-z0-9-]+/g, "-")
			.replace(/^-+|-+$/g, "")
			.slice(0, 29) || "app"
	);
}

function Configure({ repo }: { repo: Repo }) {
	const api = useApi();
	const qc = useQueryClient();
	const regions = useQuery({ queryKey: ["regions"], queryFn: () => api.regions(), staleTime: Infinity });
	// undefined: let detect pick the first blok.json; then the picker sets it.
	const [root, setRoot] = useState<string | undefined>(undefined);
	const [branch, setBranch] = useState(repo.default_branch);
	const ref = useDebounced(branch.trim(), 500);
	const installation_id = repo.installation_id ?? undefined;
	const det = useQuery({
		queryKey: ["detect", repo.full_name, ref, root],
		queryFn: () => api.detect({ repo: repo.full_name, ref, root_dir: root, installation_id }),
		enabled: ref.length > 0,
		retry: false,
		staleTime: Number.POSITIVE_INFINITY,
		placeholderData: (prev) => prev,
	});
	const roots = det.data?.blok_json_paths.map((p) => p.replace(/blok\.json$/, "")) ?? [];
	const defaultName = slug(det.data?.name || repo.name);
	const [name, setName] = useState<string | null>(null);
	const [region, setRegion] = useState("");
	const [chosenPlan, setPlan] = useState<Plan | null>(null);
	const plan = chosenPlan ?? det.data?.suggested_tier ?? "hibernate";
	const defaultRegion = regions.data?.find((r) => r.default)?.id ?? regions.data?.[0]?.id ?? "";
	const [env, setEnv] = useState<Record<string, string>>({});
	const [conns, setConns] = useState<Record<string, Rows>>({});
	const projectName = name ?? defaultName;
	const nameOk = NAME_RE.test(projectName);

	// Fill the variables and connection fields from what was detected, keeping what was typed.
	useEffect(() => {
		const d = det.data;
		if (!d) return;
		setEnv((old) => Object.fromEntries(d.env.map((k) => [k, old[k] ?? ""])));
		// Detect names a connection's provider, not its fields: the rows start empty.
		setConns((old) => Object.fromEntries(d.connections.map((c) => [c.name, old[c.name] ?? [["", ""]]])));
	}, [det.data]);

	const create = useMutation({
		mutationFn: () =>
			api.createProject({
				name: projectName,
				repo: repo.full_name,
				branch: ref,
				root_dir: det.data?.root_dir ?? "",
				plan,
				region: region || defaultRegion,
				installation_id,
				// A name left blank stays unset rather than set to "".
				env: (det.data?.env ?? []).filter((key) => env[key]).map((key) => ({ key, kind: envKind(key), value: env[key] as string })),
				connections: Object.fromEntries(
					Object.entries(conns).map(([n, rows]) => [n, Object.fromEntries(rows.filter(([k]) => k.trim()))]),
				),
			}),
		onSuccess: ({ deploy_id }) => {
			qc.invalidateQueries({ queryKey: ["projects"] });
			navigate(`/deploys/${deploy_id}`);
		},
	});

	return (
		<>
			<div className="flex flex-wrap items-center gap-2.5">
				<span className="text-lg font-semibold">{repo.full_name}</span>
				<span className="inline-flex items-center gap-1 rounded-md bg-[#f5f5f5] px-2 py-0.5 text-[13px] text-[#525252]">
					<GitBranch aria-hidden="true" className="size-[13px]" />
					{ref || "—"}
				</span>
				{det.data && <span className="font-mono text-[13px] text-muted-foreground">{det.data.sha}</span>}
			</div>

			<div className="flex min-h-8 flex-wrap items-center gap-2" aria-live="polite">
				{det.isFetching ? (
					<span className="inline-flex items-center gap-2 font-medium text-[#1d4ed8]">
						<Loader2 aria-hidden="true" className="size-[15px] animate-spin" strokeWidth={2.6} />
						Reading blok.json…
					</span>
				) : det.isError ? (
					<ErrorState className="w-full" error={det.error} retry={() => det.refetch()} />
				) : (
					det.data && found(det.data).map((f) => (
						<span
							key={f}
							className="inline-flex h-8 items-center gap-1.5 rounded-full bg-[#f0fdf4] px-2.5 text-[13px] font-medium text-[#166534]"
						>
							<Check aria-hidden="true" className="size-[13px]" strokeWidth={3} />
							{f}
						</span>
					))
				)}
			</div>
			{!det.isFetching &&
				det.data?.warnings.map((w) => (
					<p key={w} className="-mt-2 flex items-start gap-2 text-[13px] text-[#92400e]">
						<TriangleAlert aria-hidden="true" className="mt-0.5 size-3.5 flex-none" />
						{w}
					</p>
				))}

			<div className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,220px),1fr))] gap-3.5">
				<div>
					<Label htmlFor="name" className="mb-1.5 text-[13px]">
						Project name
					</Label>
					<Input
						id="name"
						value={projectName}
						onChange={(e) => setName(e.target.value)}
						aria-invalid={!nameOk}
						aria-describedby="name-hint"
					/>
					<p id="name-hint" className={cn("mt-1 text-[13px]", nameOk ? "sr-only" : "text-[#b91c1c]")}>
						3 to 29 lowercase letters, digits or hyphens, starting with a letter.
					</p>
				</div>
				<div>
					<Label htmlFor="region" className="mb-1.5 text-[13px]">
						Region
					</Label>
					<select
						id="region"
						className="h-11 w-full rounded-[10px] border border-[#e5e5e5] bg-white px-3 text-base"
						value={region || defaultRegion}
						onChange={(e) => setRegion(e.target.value)}
						disabled={!regions.data}
					>
						{(regions.data ?? []).map((r) => (
							<option key={r.id} value={r.id}>
								{r.name}
								{r.note ? ` · ${r.note}` : ""}
							</option>
						))}
					</select>
				</div>
				<div>
					<Label htmlFor="branch" className="mb-1.5 text-[13px]">
						Branch
					</Label>
					<Input id="branch" value={branch} onChange={(e) => setBranch(e.target.value)} className="font-mono text-sm" />
				</div>
				{roots.length > 1 && (
					<div>
						<Label htmlFor="root" className="mb-1.5 text-[13px]">
							Root directory
						</Label>
						<select
							id="root"
							className="h-11 w-full rounded-[10px] border border-[#e5e5e5] bg-white px-3 font-mono text-sm"
							value={det.data?.root_dir ?? ""}
							onChange={(e) => setRoot(e.target.value)}
						>
							{roots.map((r) => (
								<option key={r} value={r}>
									{rootLabel(r)}
								</option>
							))}
						</select>
					</div>
				)}
			</div>

			<PlanPicker value={plan} onChange={setPlan} />

			{det.data && det.data.env.length > 0 && (
				<Section title="Environment variables" meta={`${det.data.env.length} from blok.json`} open>
					<div
						className="flex flex-col gap-2"
						onPaste={(e) => {
							const p = pasted(e);
							if (p) setEnv((old) => Object.fromEntries(fillRows(Object.entries(old), p).filter(([k]) => k in old)));
						}}
					>
						{det.data.env.map((key) => (
							<div key={key} className="grid grid-cols-2 gap-2">
								<Input aria-label="Name" value={key} readOnly className="font-mono text-sm" />
								<Input
									aria-label={`Value of ${key}`}
									value={env[key] ?? ""}
									onChange={(e) => setEnv({ ...env, [key]: e.target.value })}
								/>
							</div>
						))}
					</div>
				</Section>
			)}

			{det.data && det.data.connections.length > 0 && (
				<Section
					title="Connections"
					meta={`${det.data.connections.filter((c) => !c.optional).length} need secrets`}
					open
					hint="Secrets are stored encrypted and never shown again. Paste a JSON object or .env lines into a field to fill the whole card, or a JSON object of all connections to fill them all."
				>
					<div
						className="grid grid-cols-[repeat(auto-fill,minmax(min(100%,300px),1fr))] gap-3"
						onPaste={(e) => {
							const p = pasted(e);
							if (!p) return;
							const names = det.data?.connections.map((c) => c.name) ?? [];
							const many = names.filter((n) => p[n] && typeof p[n] === "object");
							if (many.length)
								setConns((old) => {
									const next = { ...old };
									for (const n of many) next[n] = fillRows(old[n] ?? [], p[n] as Record<string, unknown>);
									return next;
								});
							else {
								const card = (e.target as HTMLElement).closest<HTMLElement>("[data-conn]")?.dataset.conn;
								if (card) setConns((old) => ({ ...old, [card]: fillRows(old[card] ?? [], p) }));
							}
						}}
					>
						{det.data.connections.map((c) => (
							<ConnectionCard
								key={c.name}
								name={c.name}
								provider={c.provider}
								optional={c.optional}
								rows={conns[c.name] ?? []}
								onChange={(rows) => setConns((old) => ({ ...old, [c.name]: rows }))}
							/>
						))}
					</div>
				</Section>
			)}

			<div className="flex items-center gap-2.5 rounded-xl px-4 py-3.5 text-muted-foreground shadow-[0_0_0_1px_#ebebeb]">
				<ChevronRight aria-hidden="true" className="size-3.5" />
				<span className="font-medium">Frontend build</span>
				<span className="text-[13px]">Inertia and SSR</span>
				<span className="ml-auto">
					<Soon />
				</span>
			</div>

			{create.isError && <ErrorState error={create.error} />}
			<Button
				variant="brand"
				size="xl"
				disabled={!det.data || !nameOk || create.isPending}
				onClick={() => create.mutate()}
			>
				{create.isPending && <Loader2 aria-hidden="true" className="animate-spin" />}
				Deploy {projectName}
			</Button>
			<p className="-mt-2 text-center text-[13px] text-muted-foreground">
				{det.data?.needs_db === false ? "Live in about 2 minutes" : "Postgres database included · live in about 2 minutes"}
			</p>
		</>
	);
}

const envKind = (key: string) => (key.startsWith("BLOK_PUBLIC_") ? "public" : "variable");

function found(d: Detected) {
	const t = d.workflows;
	const parts = [
		t.http && `${t.http} HTTP`,
		t.cron && `${t.cron} ${t.cron === 1 ? "cron" : "crons"}`,
		t.queue && `${t.queue} ${t.queue === 1 ? "queue" : "queues"}`,
		t.mcp && `${t.mcp} MCP`,
	].filter(Boolean);
	return [
		`${d.root_dir}blok.json`,
		d.runtimes.map((r) => RUNTIME[r] ?? r.replace(/^runtime\./, "")).join(", "),
		`${t.total} workflows`,
		parts.join(" · "),
		`${d.migrations} ${d.migrations === 1 ? "migration" : "migrations"}`,
		d.needs_db && "Postgres",
		d.has_dockerfile && "Dockerfile",
	].filter(Boolean) as string[];
}

const RUNTIME: Record<string, string> = {
	"runtime.nodejs": "Node.js",
	"runtime.bun": "Bun",
	"runtime.python3": "Python",
	"runtime.wasi": "WASI",
	"runtime.go": "Go",
	"runtime.rust": "Rust",
};

function pasted(e: ClipboardEvent): Record<string, unknown> | null {
	const text = e.clipboardData.getData("text");
	const p = parsePasted(text);
	// A single value pasted into one field stays a normal paste.
	if (!p || (!text.trim().startsWith("{") && !text.includes("\n"))) return null;
	e.preventDefault();
	return p;
}

function Section({
	title,
	meta,
	hint,
	open,
	children,
}: {
	title: string;
	meta: string;
	hint?: string;
	open?: boolean;
	children: ReactNode;
}) {
	return (
		<details open={open} className="rounded-xl shadow-[0_0_0_1px_#ebebeb]">
			<summary className="flex min-h-6 items-center gap-2.5 px-4 py-3.5">
				<ChevronRight aria-hidden="true" className="chev size-3.5 transition-transform" strokeWidth={2.4} />
				<span className="font-medium">{title}</span>
				<span className="ml-auto text-[13px] text-muted-foreground">{meta}</span>
			</summary>
			<div className="flex flex-col gap-3 px-4 pb-4">
				{hint && <p className="text-[13px] text-muted-foreground">{hint}</p>}
				{children}
			</div>
		</details>
	);
}

export function ConnectionCard({
	name,
	provider,
	optional,
	rows,
	onChange,
	bare,
}: {
	name: string;
	provider: string;
	optional?: boolean;
	rows: Rows;
	onChange: (rows: Rows) => void;
	/** Without its own frame and title (inside another card). */
	bare?: boolean;
}) {
	const set = (i: number, k: 0 | 1, v: string) => onChange(rows.map((r, j) => (j === i ? (k ? [r[0], v] : [v, r[1]]) : r)));
	const filled = rows.filter(([k, v]) => k && v).length;
	return (
		<fieldset data-conn={name} className={cn("flex flex-col gap-2", !bare && "rounded-xl p-3 shadow-[0_0_0_1px_#ebebeb]")}>
			<legend className="sr-only">Connection {name}</legend>
			<div className={cn("flex items-center gap-2", bare && "hidden")}>
				<span className="font-mono text-[13px] font-medium">{name}</span>
				{provider !== name && <span className="text-[13px] text-muted-foreground">{provider}</span>}
				{optional && <span className="text-[13px] text-muted-foreground">optional</span>}
				<span className={cn("ml-auto text-[12px]", filled ? "text-[#166534]" : "text-muted-foreground")}>
					{filled ? `${filled} set` : "Not set"}
				</span>
			</div>
			{rows.map(([k, v], i) => (
				<div key={i} className="grid grid-cols-[minmax(0,0.8fr)_minmax(0,1.2fr)] gap-2">
					<Input
						aria-label={`${name} field name`}
						placeholder="field"
						value={k}
						onChange={(e) => set(i, 0, e.target.value)}
						className="h-10 font-mono text-[13px]"
					/>
					<Input
						aria-label={`${name}.${k || "field"} value`}
						type="password"
						autoComplete="off"
						placeholder="value"
						value={v}
						onChange={(e) => set(i, 1, e.target.value)}
						className="h-10 text-sm"
					/>
				</div>
			))}
			<Button
				type="button"
				variant="ghost"
				size="sm"
				className="self-start"
				onClick={() => onChange([...rows, ["", ""]])}
				disabled={rows.some(([key]) => !key)}
			>
				<Plus aria-hidden="true" />
				Add field
			</Button>
			{rows.some(([key], i) => rows.findIndex(([o]) => sameKey(o, key)) !== i && key) && (
				<p className="text-[12px] text-[#b45309]">Two fields have the same name.</p>
			)}
		</fieldset>
	);
}
