// In-memory implementation of the Api for `VITE_MOCK=1` and the tests.
// Times are the ones measured in azure.md §8: an image builds in about 80 s,
// a cold start takes about 3 s on Express (Hibernate) and 31 s on the
// standard environment (Always-on), a rollback serves in 7 s and 35 s.
import {
	type Api,
	ApiError,
	type Deploy,
	type DeploySummary,
	type Detected,
	type Domain,
	type EnvChange,
	type EnvVar,
	type FailedStep,
	type GitHubStatus,
	type Pending,
	type PhaseStatus,
	type Plan,
	type Project,
	type PublicKey,
	type Repo,
	type RuntimeLine,
	type Trigger,
	type Wake,
} from "./api";
import { navigate } from "./router";

const BUILD_S = 80;
const START_S: Record<Plan, number> = { hibernate: 3.2, always_on: 31.4 };
const ROLLBACK_S: Record<Plan, number> = { hibernate: 7, always_on: 35 };
const ENV_HOST: Record<string, string> = {
	centralus: "kindrock-5e1f0a2c.centralus",
	eastus2: "mossyfield-90c3b1d7.eastus2",
	brazilsouth: "quietbay-77e0a4f2.brazilsouth",
};

interface MDeploy extends DeploySummary {
	project_id: string;
	plan: Plan;
	/** Wall-clock start, ms. */
	t0: number;
	/** The timeline in seconds since t0: [offset, phase, text]. */
	script: [number, 0 | 1 | 2, string][];
	fail?: { at: number; step: FailedStep; reason: string };
}

interface MProject {
	id: string;
	name: string;
	repo: string;
	branch: string;
	root_dir: string;
	plan: Plan;
	region: string;
	url: string;
	current: string | null;
	triggers: Trigger[];
	migrations: number;
	last_migration: string | null;
	env: EnvVar[];
	connections: { name: string; provider: string; fields: string[]; version: number }[];
	domains: Domain[];
	pending: Pending | null;
	wakes: Wake[];
	usage: { month_usd: number; awake_hours: number | null; requests: number };
	created_at: string;
	workflows: number;
	crons: number;
	runtimes: string;
}

const GATEWAY_CONNECTIONS: [string, string, string[]][] = [
	["asaas", "asaas", ["apiKey", "baseUrl"]],
	["asaas-webhook", "asaas-webhook", ["token"]],
	["jwt", "jwt", ["secret"]],
	["mail", "resend", ["apiKey", "baseUrl"]],
	["api-key-pepper", "api-key-pepper", ["secret"]],
	["blocklist-key", "blocklist-key", ["secret"]],
	["merchant-webhook", "merchant-webhook", ["secret"]],
	["ledger-head", "ledger-head", ["secret"]],
	["memberkit", "memberkit", ["apiKey", "baseUrl"]],
	["cademi", "cademi", ["apiKey", "baseUrl"]],
	["astron", "astron", ["apiKey", "baseUrl"]],
	["timehibrido", "timehibrido", ["apiKey", "baseUrl"]],
];

// `roots`: the directories that hold a blok.json ("" is the repository root).
const REPOS: (Repo & { roots: string[] })[] = [
	{ full_name: "well-prado/HybridPay", name: "HybridPay", default_branch: "main", pushed_at: ago(2 * 3600), installation_id: 1, roots: ["gateway/", "research/core26/repro/"] },
	{ full_name: "well-prado/azproof", name: "azproof", default_branch: "main", pushed_at: ago(26 * 3600), installation_id: 1, roots: [""] },
	{ full_name: "well-prado/notify-bot", name: "notify-bot", default_branch: "main", pushed_at: ago(3 * 86400), installation_id: 1, roots: [""] },
	{ full_name: "well-prado/marketing-site", name: "marketing-site", default_branch: "main", pushed_at: ago(8 * 86400), installation_id: 1, roots: [] },
];

function detectFor(repo: string, root?: string): Detected {
	const r = REPOS.find((x) => x.full_name === repo);
	if (!r?.roots.length) throw new ApiError(422, "no_blok_json", "No blok.json in this repository.");
	const root_dir = root !== undefined && r.roots.includes(root) ? root : (r.roots[0] as string);
	const base = { root_dir, blok_json_paths: r.roots.map((x) => `${x}blok.json`), has_dockerfile: false, needs_db: true, warnings: [] };
	if (repo === "well-prado/HybridPay" && root_dir === "gateway/") {
		const crons = ["payments/resolve-sweep", "ops/invariants", "subscriptions/open-sweep", "recon/daily", "carts/expire", "payouts/settle"];
		return {
			...base,
			sha: "a41c9e2",
			name: "gateway",
			runtimes: ["runtime.bun"],
			workflows: { total: 106, http: 59, cron: 26, queue: 46, mcp: 0, code: 0 },
			crons: Array.from({ length: 26 }, (_, i) => ({
				id: `${crons[i % crons.length]}${i < crons.length ? "" : `-${i}`}@1`,
				schedule: i === 0 ? "* * * * *" : "*/5 * * * *",
				timezone: "America/Sao_Paulo",
			})),
			migrations: 35,
			env: ["BLOK_PUBLIC_CHECKOUT_URL"],
			connections: GATEWAY_CONNECTIONS.map(([name, provider]) => ({ name, provider, optional: false, nodes: [`${name}/call@1`] })),
			suggested_tier: "always_on",
			warnings: ["26 crons fire every few minutes: on Hibernate the app would rarely sleep."],
		};
	}
	return {
		...base,
		sha: "92ad4c1",
		name: r.name.toLowerCase(),
		runtimes: ["runtime.nodejs"],
		workflows: { total: 3, http: 2, cron: 1, queue: 0, mcp: 0, code: 0 },
		crons: [{ id: "reports/daily@1", schedule: "0 9 * * *", timezone: null }],
		migrations: 1,
		env: ["SUPPORT_EMAIL"],
		connections: [],
		suggested_tier: "hibernate",
	};
}

function ago(seconds: number) {
	return new Date(Date.now() - seconds * 1000).toISOString();
}

function sha() {
	return Math.random().toString(16).slice(2, 9).padEnd(7, "0");
}

function buildScript(p: MProject, n: number, commit: string, first: boolean): MDeploy["script"] {
	const start = START_S[p.plan];
	const s: MDeploy["script"] = [
		[0, 0, `Deploy #${n} queued · ${p.repo} at ${commit} (${p.branch})`],
		[1, 0, `Downloading the commit tarball · root ${p.root_dir || "/"}`],
		[2, 0, "No Dockerfile, running blokctl deploy init --target cloudrun"],
		[4, 0, "Uploading source to crblokcloudcus · 1.8 MiB"],
		[8, 0, "[image] Step 1/6 FROM crblokcloudcus.azurecr.io/blokctl:3.0.0-beta.6"],
		[12, 0, "[image] Step 2/6 COPY blok.json nodes/ workflows/ migrations/"],
		[19, 0, `[image] Step 3/6 RUN bun install --production · ${p.runtimes}`],
		[41, 0, "[image] Step 4/6 RUN blokctl build"],
		[56, 0, `[image] Step 5/6 RUN blokctl check · ${p.workflows} workflows checked`],
		[70, 0, `[image] Step 6/6 pushing apps/${p.name}:d${n}`],
		[78, 0, `Pushed apps/${p.name}:d${n} · sha256:${sha()}…${sha().slice(0, 4)}`],
		[BUILD_S, 0, "✓ Built in 1m20s"],
	];
	const t = BUILD_S;
	if (first) s.push([t + 0.2, 1, `Creating database ${p.name} and its role`]);
	s.push(
		[t + 0.4, 1, `Setting secrets DATABASE_URL, BLOK_JWT_SECRET, BLOK_CONNECTIONS_JSON (${p.connections.length} connections)`],
		[t + 0.6, 1, `Starting ${p.name} · ${p.plan === "hibernate" ? "Hibernate" : "Always-on"} · ${p.region}`],
		[t + start * 0.6, 1, `blokctl serve: applied ${p.migrations} migrations`],
		[t + start * 0.8, 1, `blokctl serve: listening on :8080 · ${p.workflows} workflows`],
		[t + start - 0.1, 1, "GET /ready → 200"],
		[t + start, 1, `✓ Started in ${start} s`],
	);
	if (p.plan === "always_on") s.push([t + start + 0.5, 2, `Traffic 100 % to ca-${p.name}--d${n}, the previous revision deactivated`]);
	if (p.crons) s.push([t + start + 0.8, 2, `Clock: ${p.crons} crons saved`]);
	s.push([t + start + 1, 2, `✓ Live at ${p.url}`]);
	return s;
}

function rollbackScript(p: MProject, n: number, to: number): MDeploy["script"] {
	const t = ROLLBACK_S[p.plan];
	return p.plan === "always_on"
		? [
				[0, 1, `Rollback #${n}: reactivating revision ca-${p.name}--d${to}`],
				[t * 0.5, 1, "Revision active · waiting for /ready"],
				[t - 0.2, 1, "GET /ready → 200"],
				[t, 2, `✓ Traffic 100 % to ca-${p.name}--d${to} · nothing rebuilt`],
			]
		: [
				[0, 1, `Rollback #${n}: serving the image of deploy #${to} with its variables`],
				[t - 0.2, 1, "GET /ready → 200"],
				[t, 2, `✓ Live again on deploy #${to} · nothing rebuilt`],
			];
}

export function createMockApi(opts: { speed?: number; signupOpen?: boolean; latency?: number } = {}): Api {
	const speed = opts.speed ?? 1;
	const latency = opts.latency ?? 120;
	const bootAt = Date.now();
	let signupOpen = opts.signupOpen ?? true;
	let authed = false;
	let signedOut = () => {};
	const github: GitHubStatus = { connected: false, app_slug: null, install_url: null, installations: 0, token_fallback: false };
	const projects = new Map<string, MProject>();
	const deploys = new Map<string, MDeploy>();
	let nextId = 1;
	let key: Promise<PublicKey> | undefined;

	// seconds since a deploy started, on the mock clock
	const elapsed = (d: MDeploy) => ((Date.now() - d.t0) / 1000) * speed;
	const total = (d: MDeploy) => d.script[d.script.length - 1]?.[0] ?? 0;

	function state(d: MDeploy): DeploySummary["status"] {
		if (d.status === "superseded") return d.status;
		const e = elapsed(d);
		if (d.fail && e >= d.fail.at) return "failed";
		if (e >= total(d)) return "live";
		const phase = [...d.script].reverse().find(([t]) => t <= e)?.[1] ?? 0;
		return phase === 0 ? "building" : "starting";
	}

	// The mock clock runs `speed` times faster; times are reported so the
	// panel's own arithmetic (now - created_at) shows mock seconds.
	const at = (d: MDeploy, offset: number) => new Date(Date.now() - (elapsed(d) - offset) * 1000).toISOString();

	function summary(d: MDeploy): DeploySummary {
		const status = state(d);
		const end = d.fail && status === "failed" ? d.fail.at : total(d);
		const done = status === "live" || status === "failed" || status === "superseded";
		return {
			id: d.id,
			n: d.n,
			kind: d.kind,
			sha: d.sha,
			message: d.message,
			branch: d.branch,
			status,
			failed_step: status === "failed" ? (d.fail?.step ?? null) : null,
			rollback_of: d.rollback_of,
			created_at: d.created_at || at(d, 0),
			finished_at: done ? (d.finished_at ?? at(d, end)) : null,
		};
	}

	function settle() {
		// A deploy that reaches live becomes current; the one before is superseded.
		for (const p of projects.values()) {
			const live = [...deploys.values()]
				.filter((d) => d.project_id === p.id && d.status !== "superseded" && state(d) === "live")
				.sort((a, b) => b.n - a.n)[0];
			if (live && live.id !== p.current) {
				// Freeze both ends together: at() slides with the sped-up clock.
				if (!live.finished_at) {
					live.created_at = at(live, 0);
					live.finished_at = at(live, total(live));
				}
				const prev = p.current ? deploys.get(p.current) : undefined;
				if (prev) prev.status = "superseded";
				p.current = live.id;
			}
		}
	}

	function projectStatus(p: MProject): Project["status"] {
		const all = [...deploys.values()].filter((d) => d.project_id === p.id).sort((a, b) => b.n - a.n);
		const last = all[0];
		if (last && (state(last) === "building" || state(last) === "starting")) return "deploying";
		if (last && state(last) === "failed") return "failed";
		return p.plan === "hibernate" ? "asleep" : "running";
	}

	function view(p: MProject): Project {
		settle();
		const all = [...deploys.values()].filter((d) => d.project_id === p.id).sort((a, b) => b.n - a.n);
		return {
			id: p.id,
			name: p.name,
			slug: p.name,
			repo: p.repo,
			installation_id: 1,
			current_deploy_id: p.current,
			pending: !!p.pending,
			status: projectStatus(p),
			plan: p.plan,
			region: p.region,
			url: p.url,
			last_deploy: all[0] ? summary(all[0]) : null,
			next_wake_at: p.plan === "hibernate" ? (p.wakes[0]?.at ?? null) : null,
			replicas: p.plan === "always_on" ? 1 : null,
			triggers: p.triggers,
			branch: p.branch,
			root_dir: p.root_dir,
			database: { name: p.name, migrations: p.migrations, last_migration: p.last_migration },
			created_at: p.created_at,
		};
	}

	const nextN = (p: MProject) =>
		Math.max(0, ...[...deploys.values()].filter((x) => x.project_id === p.id).map((x) => x.n)) + 1;

	function addDeploy(
		p: MProject,
		d: Pick<MDeploy, "kind" | "sha" | "message" | "script"> & Partial<MDeploy>,
		startedAgo = 0,
	): MDeploy {
		const full: MDeploy = {
			id: `d_${nextId++}`,
			n: nextN(p),
			branch: p.branch,
			status: "queued",
			failed_step: null,
			rollback_of: null,
			created_at: "",
			finished_at: null,
			project_id: p.id,
			plan: p.plan,
			t0: Date.now() - (startedAgo * 1000) / speed,
			...d,
		};
		deploys.set(full.id, full);
		return full;
	}

	function newProject(p: Omit<MProject, "id" | "url" | "current" | "created_at">, createdAgo: number): MProject {
		const id = `p_${nextId++}`;
		const host = `${p.name}.${ENV_HOST[p.region] ?? ENV_HOST.centralus}.azurecontainerapps.io`;
		const mp: MProject = { ...p, id, url: `https://${host}`, current: null, created_at: ago(createdAgo) };
		projects.set(id, mp);
		return mp;
	}

	function history(p: MProject, rows: [string, string, number, FailedStep?][]) {
		// rows: [sha, message, hours ago, failed step?], oldest first
		for (const [commit, message, hours, failed] of rows) {
			const script = buildScript(p, nextN(p), commit, nextN(p) === 1);
			const d = addDeploy(p, { kind: "push", sha: commit, message, script }, hours * 3600);
			if (failed) d.fail = { at: 56, step: failed, reason: "blokctl check: a workflow names a node with no contract" };
			settle();
		}
	}

	function seed() {
		const gateway = newProject(
			{
				name: "gateway",
				repo: "well-prado/HybridPay",
				branch: "main",
				root_dir: "gateway/",
				plan: "always_on",
				region: "centralus",
				triggers: [
					{ type: "http", label: "POST /v1/payments" },
					{ type: "http", label: "GET /v1/payments/:id" },
					{ type: "queue", label: "psp/events@1" },
					{ type: "cron", label: "payments/resolve-sweep@1" },
					{ type: "cron", label: "recon/daily@1" },
				],
				migrations: 35,
				last_migration: "0043_merchant_api_keys.sql",
				env: [{ key: "BLOK_PUBLIC_CHECKOUT_URL", kind: "public", value: "https://pay.example.com/checkout" }],
				connections: GATEWAY_CONNECTIONS.map(([name, provider, fields]) => ({ name, provider, fields, version: 1 })),
				domains: [
					{
						host: "pay-dev.example.com",
						status: "active",
						cname: { name: "pay-dev.example.com", value: "gateway.kindrock-5e1f0a2c.centralus.azurecontainerapps.io" },
						txt: { name: "asuid.pay-dev.example.com", value: "7F3A9C2E41B0D8E5F6A7B8C9D0E1F2A3B4C5D6E7F8A9B0C1D2E3F4A5B6C7D8E9" },
						error: null,
					},
				],
				pending: null,
				wakes: [
					{ at: inMinutes(1), kind: "cron", target: "payments/resolve-sweep@1", reason: "Cron, every minute" },
					{ at: inMinutes(4), kind: "cron", target: "ops/invariants@1", reason: "Cron, every 5 minutes" },
					{ at: inMinutes(9), kind: "cron", target: "subscriptions/open-sweep@1", reason: "Cron, every 10 minutes" },
				],
				usage: { month_usd: 1.21, awake_hours: null, requests: 48210 },
				workflows: 106,
				crons: 26,
				runtimes: "runtime.bun",
			},
			5 * 86400,
		);
		history(gateway, [
			["92ad4c1", "Initial import", 50],
			["1e4a9d6", "feat(db): ledger chain", 30],
			["77c1f2a", "chore: add recon/daily@1", 26, "build"],
			["5d0e3b8", "feat(payments): wait for Pix before shipping", 25],
			["b7d21f0", "fix(refunds): close the window at 7 days", 6],
			["a41c9e2", "feat(merchants): API keys with a pepper", 0.2],
		]);

		const xp = newProject(
			{
				name: "azproofxp",
				repo: "well-prado/azproof",
				branch: "main",
				root_dir: "",
				plan: "hibernate",
				region: "centralus",
				triggers: [
					{ type: "http", label: "GET /ping" },
					{ type: "http", label: "POST /delay" },
					{ type: "cron", label: "ticks/write@1" },
				],
				migrations: 2,
				last_migration: "0002_ticks.sql",
				env: [
					{ key: "SUPPORT_EMAIL", kind: "variable", value: "support@example.com" },
					{ key: "BLOK_PUBLIC_APP_NAME", kind: "public", value: "Azproof XP" },
				],
				connections: [],
				domains: [],
				pending: null,
				wakes: [
					{ at: atHour(18), kind: "cron", target: "carts/expire@1", reason: "Cron, every 6 hours" },
					{ at: atHour(20, 15), kind: "run", target: "run r_7Q2", reason: "Payment wait times out" },
					{ at: atHour(9, 0, 1), kind: "cron", target: "reports/daily@1", reason: "Cron, every day" },
				],
				usage: { month_usd: 0.03, awake_hours: 1.2, requests: 860 },
				workflows: 8,
				crons: 2,
				runtimes: "runtime.nodejs",
			},
			2 * 86400,
		);
		history(xp, [
			["92ad4c1", "Initial import", 2],
			["a41c9e2", "feat(orders): add MCP tool get_order_status", 0.2],
		]);

		const ap = newProject(
			{
				name: "azproof",
				repo: "well-prado/azproof",
				branch: "main",
				root_dir: "",
				plan: "always_on",
				region: "centralus",
				triggers: [
					{ type: "http", label: "POST /orders" },
					{ type: "http", label: "GET /orders/:id" },
					{ type: "cron", label: "reports/daily@1" },
					{ type: "mcp", label: "get_order_status" },
				],
				migrations: 2,
				last_migration: "0002_orders.sql",
				env: [],
				connections: [],
				domains: [],
				pending: null,
				wakes: [{ at: atHour(9, 0, 1), kind: "cron", target: "reports/daily@1", reason: "Cron, every day" }],
				usage: { month_usd: 0.13, awake_hours: null, requests: 12_400 },
				workflows: 5,
				crons: 1,
				runtimes: "runtime.nodejs",
			},
			3 * 86400,
		);
		history(ap, [["e52f7c0", "fix(cron): fire the missed tick once on boot", 2]]);

		const bot = newProject(
			{
				name: "notify-bot",
				repo: "well-prado/notify-bot",
				branch: "main",
				root_dir: "",
				plan: "hibernate",
				region: "brazilsouth",
				triggers: [
					{ type: "http", label: "POST /receipts" },
					{ type: "cron", label: "receipts/retry@1" },
				],
				migrations: 1,
				last_migration: "0001_init.sql",
				env: [],
				connections: [{ name: "mail", provider: "resend", fields: ["apiKey"], version: 1 }],
				domains: [],
				pending: null,
				wakes: [],
				usage: { month_usd: 0, awake_hours: 0, requests: 0 },
				workflows: 3,
				crons: 1,
				runtimes: "runtime.nodejs",
			},
			86400,
		);
		history(bot, [["3c9e1aa", "feat: send WhatsApp receipts", 24, "build"]]);
	}
	seed();

	const need = () => {
		if (!authed) {
			signedOut();
			throw new ApiError(401, "unauthenticated", "Sign in again.");
		}
	};
	const find = (id: string) => {
		need();
		const p = projects.get(id);
		if (!p) throw new ApiError(404, "not_found", "No such project.");
		return p;
	};
	const wait = <T>(v: T, ms = latency) => new Promise<T>((r) => setTimeout(() => r(v), ms));
	const signIn = async (email: string, password: string) => {
		if (!email.includes("@") || password.length < 8)
			throw new ApiError(401, "invalid_credentials", "Invalid email or password.");
		authed = true;
		localStorage.setItem("blokcloud.refresh", "rt_mock");
		await wait(null);
	};

	return {
		signupOpen: () => wait(signupOpen),
		signIn,
		signUp: async (email, password) => {
			if (!signupOpen) throw new ApiError(403, "signup_closed", "Signup is closed.");
			if (!email.includes("@") || password.length < 8)
				throw new ApiError(400, "invalid_credentials", "Valid email and password (min 8 chars) required.");
			signupOpen = false;
			await signIn(email, password);
		},
		restore: async () => {
			authed = localStorage.getItem("blokcloud.refresh") === "rt_mock";
			return wait(authed);
		},
		signOut: () => {
			authed = false;
			localStorage.removeItem("blokcloud.refresh");
			signedOut();
		},
		onSignedOut: (fn) => {
			signedOut = fn;
		},
		publicKey: async () => {
			key ??= crypto.subtle
				.generateKey(
					{ name: "RSA-OAEP", modulusLength: 2048, publicExponent: new Uint8Array([1, 0, 1]), hash: "SHA-256" },
					true,
					["encrypt", "decrypt"],
				)
				.then(async (pair) => ({ kid: "mock-1", jwk: await crypto.subtle.exportKey("jwk", pair.publicKey) }));
			return key;
		},

		projects: () => {
			need();
			return wait([...projects.values()].map(view));
		},
		usageSummary: () => {
			need();
			const all = [...projects.values()].map(view);
			const count = (st: Project["status"]) => all.filter((p) => p.status === st).length;
			return wait({
				projects: all.length,
				deploying: count("deploying"),
				running: count("running"),
				asleep: count("asleep"),
				failed: count("failed"),
				deploys: deploys.size,
				cost: [...projects.values()].reduce((s, p) => s + (p.usage.month_usd ?? 0), 0),
			});
		},
		project: (id) => wait(view(find(id))),
		usage: (id) => wait(find(id).usage),
		wakes: (id, limit) => wait([...find(id).wakes].sort((a, b) => a.at.localeCompare(b.at)).slice(0, limit)),
		deploys: (id) => {
			const p = find(id);
			settle();
			const list = [...deploys.values()].filter((d) => d.project_id === p.id).sort((a, b) => b.n - a.n);
			return wait(list.map(summary));
		},
		deploy: (id) => {
			need();
			const d = deploys.get(id);
			if (!d) return Promise.reject(new ApiError(404, "not_found", "No such deploy."));
			settle();
			const p = projects.get(d.project_id) as MProject;
			const s = summary(d);
			const e = elapsed(d);
			const phaseEnd = (k: number) => Math.max(...d.script.filter(([, ph]) => ph === k).map(([t]) => t));
			const phaseStart = (k: number) => Math.min(...d.script.filter(([, ph]) => ph === k).map(([t]) => t));
			const phases: Deploy["phases"] = (["build", "start", "live"] as const).map((name, k) => {
				const has = d.script.some(([, ph]) => ph === k);
				if (!has) return { name, status: "skipped", started_at: null, finished_at: null };
				const from = k === 0 ? 0 : phaseStart(k);
				const to = phaseEnd(k);
				const fail = s.status === "failed" ? (d.fail?.at ?? 0) : null;
				const status: PhaseStatus =
					s.status === "live" || s.status === "superseded"
						? "done"
						: fail !== null
							? fail > to
								? "done"
								: fail >= from
									? "failed"
									: "pending"
							: e >= to
								? "done"
								: e >= from
									? "running"
									: "pending";
				return {
					name,
					status,
					started_at: status === "pending" ? null : at(d, from),
					finished_at: status === "done" ? at(d, to) : status === "failed" ? at(d, fail ?? to) : null,
				};
			});
			return wait({
				...s,
				project_id: p.id,
				project_name: p.name,
				url: p.url,
				phases,
				settings: { plan: d.plan },
				image:`crblokcloudcus.azurecr.io/apps/${p.name}:d${d.rollback_of ?? d.n}`,
				revision: p.plan === "always_on" ? `ca-${p.name}--d${d.rollback_of ?? d.n}` : `ca-${p.name}--latest`,
				log_link: null,
			});
		},
		deployLogs: (id, after) => {
			need();
			const d = deploys.get(id);
			if (!d) return Promise.reject(new ApiError(404, "not_found", "No such deploy."));
			const e = elapsed(d);
			const upTo = d.fail ? Math.min(e, d.fail.at) : e;
			const lines = d.script.filter(([t]) => t <= upTo).map(([, , text]) => text);
			if (d.fail && e >= d.fail.at) lines.push(`✗ ${d.fail.reason}`);
			// `after` is a byte offset into the whole log, as on the real API.
			const bytes = new TextEncoder().encode(lines.map((l) => `${l}\n`).join(""));
			const status = state(d);
			return wait({
				text: new TextDecoder().decode(bytes.slice(after)),
				next: bytes.length,
				done: status === "live" || status === "failed" || status === "superseded",
			});
		},
		redeploy: (id, applyPending) => {
			const p = find(id);
			if (applyPending && p.pending) apply(p);
			const cur = p.current ? deploys.get(p.current) : undefined;
			const n = nextN(p);
			const commit = cur?.sha ?? sha();
			const d = addDeploy(p, {
				kind: "manual",
				sha: commit,
				message: applyPending ? "Settings changes" : (cur?.message ?? "Redeploy"),
				script: buildScript(p, n, commit, false),
			});
			return wait({ deploy_id: d.id, n: d.n });
		},
		rollback: (id, deployN) => {
			const p = find(id);
			const target = [...deploys.values()].find((d) => d.project_id === p.id && d.n === deployN);
			if (!target) return Promise.reject(new ApiError(404, "not_found", `No deploy #${deployN}.`));
			const to = target.rollback_of ?? target.n;
			const n = nextN(p);
			const d = addDeploy(p, {
				kind: "rollback",
				sha: target.sha,
				message: target.message,
				rollback_of: to,
				script: rollbackScript(p, n, to),
			});
			return wait({ deploy_id: d.id, n: d.n });
		},
		runtimeLogs: (id, { q, level, after }) => {
			const p = find(id);
			if (projectStatus(p) === "asleep") return wait({ lines: [], next: after });
			const lines = runtimeLines(p).filter(
				(l) =>
					l.t > after &&
					(level === "all" || l.level !== "info") &&
					`${l.source} ${l.text}`.toLowerCase().includes(q.toLowerCase()),
			);
			return wait({ lines, next: lines.at(-1)?.t ?? after });
		},
		settings: (id) => {
			const p = find(id);
			return wait({
				project_id: p.id,
				branch: p.branch,
				root_dir: p.root_dir,
				plan: p.plan,
				region: p.region,
				env: p.env.map((v) => (v.kind === "secret" ? { key: v.key, kind: v.kind, set: true } : v)),
				connections: p.connections.map((c) => ({ name: c.name, fields: c.fields, set: true, provider: c.provider })),
				domains: p.domains.map((d) => ({ ...d })),
				pending: p.pending,
			});
		},
		patchPending: (id, patch) => {
			const p = find(id);
			const next: Pending = { ...p.pending };
			if (patch.plan) next.plan = patch.plan;
			if (next.plan === p.plan) delete next.plan;
			for (const c of patch.env ?? []) {
				// Secret values arrive sealed (e1.…); the mock keeps only that one is set.
				const kept: EnvChange = "remove" in c && c.remove ? c : { key: c.key, kind: c.kind, ...(c.kind === "secret" ? { set: true } : { value: c.value }) };
				next.env = [...(next.env ?? []).filter((x) => x.key !== c.key), kept];
			}
			for (const [k, v] of Object.entries(patch.connections ?? {}))
				next.connections = { ...next.connections, [k]: v && Object.keys(v) };
			const empty = !next.plan && !next.env?.length && !Object.keys(next.connections ?? {}).length;
			p.pending = empty ? null : next;
			return wait(undefined);
		},
		discardPending: (id) => {
			find(id).pending = null;
			return wait(undefined);
		},
		addDomain: (id, host) => {
			const p = find(id);
			if (p.plan !== "always_on")
				return Promise.reject(new ApiError(409, "plan_required", "Custom domains need Always-on."));
			if (!/^[a-z0-9-]+(\.[a-z0-9-]+)+$/.test(host))
				return Promise.reject(new ApiError(400, "invalid_host", "Enter a host like app.example.com."));
			if (p.domains.some((d) => d.host === host))
				return Promise.reject(new ApiError(409, "domain_exists", `${host} is already added.`));
			const d: Domain = {
				host,
				status: "pending_dns",
				cname: { name: host, value: p.url.replace("https://", "") },
				txt: { name: `asuid.${host}`, value: Array.from({ length: 64 }, () => "0123456789ABCDEF"[Math.floor(Math.random() * 16)]).join("") },
				error: null,
			};
			p.domains.push(d);
			return wait(d);
		},
		verifyDomain: (id, host) => {
			const p = find(id);
			const d = p.domains.find((x) => x.host === host);
			if (!d) return Promise.reject(new ApiError(404, "not_found", "No such domain."));
			d.status = "verifying";
			// DNS found, then the managed certificate is issued and bound.
			setTimeout(() => (d.status = "issuing"), 3000 / speed);
			setTimeout(() => (d.status = "active"), 9000 / speed);
			return wait({ ...d });
		},
		removeDomain: (id, host) => {
			const p = find(id);
			p.domains = p.domains.filter((d) => d.host !== host);
			return wait(undefined);
		},
		deleteProject: (id, confirmName) => {
			const p = find(id);
			if (confirmName !== p.name)
				return Promise.reject(new ApiError(400, "confirm_mismatch", `Type ${p.name} to confirm.`));
			projects.delete(id);
			return wait(undefined);
		},

		githubStatus: () => {
			need();
			return wait({ ...github });
		},
		// GitHub's round trips are in-app navigations here, so the mock keeps its state.
		connectGitHub: async () => {
			need();
			await wait(null, latency * 3);
			navigate("/github/created?code=mock_code&state=mock_state");
		},
		convertGitHub: async () => {
			need();
			Object.assign(github, {
				connected: true,
				app_slug: "blok-cloud-well-prado",
				install_url: "https://github.com/apps/blok-cloud-well-prado/installations/new",
			});
			return wait({ app_slug: github.app_slug as string, install_url: github.install_url as string }, latency * 3);
		},
		installGitHub: async () => {
			github.installations = 1;
			await wait(null, latency * 3);
			navigate("/projects/new?installation_id=1&setup_action=install");
		},
		repos: () => {
			need();
			return wait(github.installations || github.token_fallback ? REPOS.map(({ roots: _, ...r }) => r) : []);
		},
		regions: () =>
			wait([
				{ id: "centralus", name: "Central US", default: true },
				{ id: "eastus2", name: "East US 2", note: "lowest price" },
				{ id: "brazilsouth", name: "Brazil South", note: "about 30–50 % more" },
			]),
		detect: async ({ repo, root_dir }) => {
			need();
			await wait(null, latency * 7);
			return detectFor(repo, root_dir);
		},
		createProject: (body) => {
			need();
			if ([...projects.values()].some((p) => p.name === body.name))
				return Promise.reject(new ApiError(409, "slug_taken", `A project named ${body.name} exists.`));
			const det = detectFor(body.repo, body.root_dir);
			const p = newProject(
				{
					name: body.name,
					repo: body.repo,
					branch: body.branch,
					root_dir: body.root_dir,
					plan: body.plan,
					region: body.region,
					triggers: [],
					migrations: det.migrations,
					last_migration: det.migrations ? `${String(det.migrations).padStart(4, "0")}_latest.sql` : null,
					env: body.env.map((v) => (v.kind === "secret" ? { key: v.key, kind: v.kind, set: true } : v)),
					connections: det.connections.map((c) => ({
						name: c.name,
						provider: c.provider,
						fields: Object.keys(body.connections[c.name] ?? {}),
						version: 1,
					})),
					domains: [],
					pending: null,
					wakes: [],
					usage: { month_usd: 0, awake_hours: body.plan === "hibernate" ? 0 : null, requests: 0 },
					workflows: det.workflows.total,
					crons: det.workflows.cron,
					runtimes: det.runtimes.join(", "),
				},
				0,
			);
			const d = addDeploy(p, {
				kind: "manual",
				sha: det.sha,
				message: "Initial import",
				script: buildScript(p, 1, det.sha, true),
			});
			return wait({ project_id: p.id, deploy_id: d.id });
		},
	};

	function apply(p: MProject) {
		const pend = p.pending;
		if (!pend) return;
		if (pend.plan) p.plan = pend.plan;
		for (const c of pend.env ?? []) {
			p.env = p.env.filter((x) => x.key !== c.key);
			if (!("remove" in c && c.remove)) p.env.push({ key: c.key, kind: c.kind ?? "variable", value: c.value });
		}
		for (const [name, fields] of Object.entries(pend.connections ?? {})) {
			const c = p.connections.find((x) => x.name === name);
			if (!fields) p.connections = p.connections.filter((x) => x.name !== name);
			else if (c) {
				c.fields = [...new Set([...c.fields, ...(fields as string[])])];
				c.version++;
			}
		}
		p.pending = null;
	}

	function runtimeLines(p: MProject): RuntimeLine[] {
		const follow = ["GET /health → 200 · 1 ms", "GET /orders/o_92 → 200 · 41 ms", "POST /orders → 202 · run r_9X1"];
		const ticks = Math.floor((Date.now() - bootAt) / 10_000);
		const live = Array.from({ length: ticks }, (_, i): RuntimeLine => ({
			t: new Date(bootAt + (i + 1) * 10_000).toISOString(),
			replica: `ca-${p.name}--r1`,
			level: "info",
			source: "http",
			text: follow[i % follow.length] ?? "",
		}));
		return [...pastLines(p), ...live];
	}

	function pastLines(p: MProject): RuntimeLine[] {
		const base = bootAt - 40 * 60 * 1000;
		const t = (min: number) => new Date(base + min * 60 * 1000).toISOString();
		if (p.name === "gateway")
			return [
				{ t: t(0), level: "info", source: "host", text: "blokctl serve: 106 workflows, 26 crons, 46 queues" },
				{ t: t(1), level: "info", source: "cron", text: "payments/resolve-sweep@1 → ok · 14 ms" },
				{ t: t(2), level: "info", source: "http", text: "POST /v1/payments → 201 · run r_9KQ waits for Pix" },
				{ t: t(3), level: "info", source: "queue", text: "psp/events@1 → ok · PAYMENT_RECEIVED · run r_9KQ" },
				{ t: t(5), level: "warn", source: "http", text: "POST /v1/payments → 422 · validation_failed: cpfCnpj is empty" },
				{ t: t(6), level: "error", source: "node", text: "asaas/charge@1 → asaas_unavailable · retry 1 of 5 · run r_8B1" },
				{ t: t(6.2), level: "info", source: "node", text: "asaas/charge@1 → ok on attempt 2 · run r_8B1" },
				{ t: t(10), level: "info", source: "cron", text: "ops/invariants@1 → ok · ledger chain intact" },
				{ t: t(20), level: "info", source: "cron", text: "subscriptions/open-sweep@1 → ok · 3 renewals" },
			];
		return [
			{ t: t(0), level: "info", source: "http", text: "POST /orders → 202 · run r_7Q2 waits for payment" },
			{ t: t(1), level: "info", source: "mcp", text: "get_order_status → ok · 12 ms" },
			{ t: t(6), level: "info", source: "host", text: "no requests for 5 min · going to sleep" },
			{ t: t(28), level: "info", source: "host", text: "woken by a request · ready in 1.4 s" },
			{ t: t(28.1), level: "info", source: "http", text: "GET /orders/o_81 → 200 · 52 ms" },
			{ t: t(28.2), level: "warn", source: "http", text: "POST /orders → 422 · validation_failed: items is empty" },
			{ t: t(29), level: "error", source: "node", text: "asaas/charge@1 → asaas_unavailable · retry 1 of 5 · run r_8B1" },
			{ t: t(29.2), level: "info", source: "node", text: "asaas/charge@1 → ok on attempt 2 · run r_8B1" },
			{ t: t(34), level: "info", source: "host", text: "no requests for 5 min · going to sleep" },
		];
	}
}

function inMinutes(m: number) {
	return new Date(Date.now() + m * 60 * 1000).toISOString();
}

function atHour(h: number, m = 0, days = 0) {
	const d = new Date();
	d.setHours(h, m, 0, 0);
	if (days || d.getTime() < Date.now()) d.setDate(d.getDate() + (days || 1));
	return d.toISOString();
}
