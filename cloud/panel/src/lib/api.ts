// The panel's view of the control plane API (panel-v1.md §4). Every shape
// here is what the panel reads or sends; the mock in mock.ts implements the
// same interface.

export type Plan = "hibernate" | "always_on";
export type ProjectStatus = "deploying" | "running" | "asleep" | "failed";
export type DeployStatus = "queued" | "building" | "starting" | "live" | "failed" | "superseded";
export type DeployKind = "push" | "manual" | "cli" | "rollback";
export type PhaseName = "build" | "start" | "live";
export type PhaseStatus = "pending" | "running" | "done" | "failed" | "skipped";
export type EnvKind = "variable" | "public" | "secret";
export type DomainStatus = "pending_dns" | "verifying" | "issuing" | "active" | "failed";
export type LogLevel = "info" | "warn" | "error";
export type FailedStep = "source" | "build" | "database" | "release" | "ready";

export interface DeploySummary {
	id: string;
	n: number;
	kind: DeployKind;
	sha: string;
	message: string;
	status: DeployStatus;
	created_at: string;
	finished_at: string | null;
	branch?: string;
	failed_step?: FailedStep | null;
	/** For kind "rollback": the deploy whose image it serves again. Optional. */
	rollback_of?: number | null;
}

export interface Trigger {
	type: "http" | "cron" | "mcp" | "queue";
	label: string;
}

/** GET /v1/projects (in `{ projects }`) and GET /v1/projects/:id. */
export interface Project {
	id: string;
	name: string;
	slug?: string;
	repo: string;
	installation_id?: number | null;
	branch: string;
	root_dir: string;
	plan: Plan;
	region: string;
	url: string;
	status: ProjectStatus;
	current_deploy_id: string | null;
	/** Settings are staged for the next deploy. */
	pending: boolean;
	next_wake_at: string | null;
	created_at: string;
	last_deploy: DeploySummary | null;
	// Optional extras the panel shows when the API sends them.
	replicas?: number | null;
	triggers?: Trigger[];
	database?: { name: string; migrations: number; last_migration: string | null } | null;
}

export interface UsageSummary {
	projects: number;
	deploying: number;
	running: number;
	asleep: number;
	failed: number;
	deploys: number;
	/** USD this month; null until billing reads it. */
	cost: number | null;
}

export interface Usage {
	month_usd: number | null;
	awake_hours: number | null;
	requests: number | null;
}

export interface Wake {
	at: string;
	kind: "cron" | "run";
	target: string;
	reason: string;
}

export interface Phase {
	name: PhaseName;
	status: PhaseStatus;
	started_at: string | null;
	finished_at: string | null;
}

export interface Deploy extends DeploySummary {
	project_id: string;
	project_name: string;
	url: string;
	phases: Phase[];
	/** The settings this deploy runs with (a rollback serves them again). */
	settings?: { plan?: Plan } | null;
	image?: string | null;
	image_digest?: string | null;
	revision?: string | null;
	log_link?: string | null;
	run_id?: string | null;
}

/** GET /v1/deploys/:id/logs?after=<byte offset>: a chunk of the ACR build log. */
export interface BuildChunk {
	text: string;
	next: number;
	done: boolean;
}

export interface RuntimeLine {
	t: string;
	level: LogLevel;
	source: string;
	text: string;
	replica?: string;
}

/** GET /v1/projects/:id/logs?after=<iso>: `next` is the `after` of the next poll. Empty while asleep. */
export interface RuntimePage {
	lines: RuntimeLine[];
	next: string;
}

/** A secret comes back as `{ key, kind: "secret", set: true }`, never with its value. */
export interface EnvVar {
	key: string;
	kind: EnvKind;
	value?: string;
	set?: boolean;
}

export interface Domain {
	host: string;
	status: DomainStatus;
	cname: { name: string; value: string };
	txt: { name: string; value: string };
	error: string | null;
}

/** An env change in a PATCH, and as it comes back in `pending` (secret values left out). */
export type EnvChange =
	| { key: string; value?: string; kind?: EnvKind; set?: boolean; remove?: undefined }
	| { key: string; remove: true };

/** Staged settings: what the PATCHes merged so far. */
export interface Pending {
	branch?: string;
	root_dir?: string;
	plan?: Plan;
	env?: EnvChange[];
	/** connection name -> its staged fields (values hidden), or null to remove it */
	connections?: Record<string, unknown>;
}

export interface PendingPatch {
	branch?: string;
	root_dir?: string;
	plan?: Plan;
	env?: EnvChange[];
	connections?: Record<string, Record<string, string> | null>;
}

export interface Settings {
	project_id: string;
	branch: string;
	root_dir: string;
	plan: Plan;
	region: string;
	env: EnvVar[];
	connections: { name: string; fields: string[]; set?: boolean; provider?: string }[];
	domains: Domain[];
	pending: Pending | null;
}

export interface GitHubStatus {
	connected: boolean;
	app_slug: string | null;
	install_url: string | null;
	/** How many installations the App has. */
	installations: number;
	/** A server-side token lists the repositories without the App. */
	token_fallback: boolean;
}

export interface Repo {
	full_name: string;
	name: string;
	default_branch: string;
	pushed_at: string;
	installation_id: number | null;
}

export interface Region {
	id: string;
	name: string;
	default?: boolean;
	note?: string | null;
}

export interface Detected {
	sha: string;
	/** The root used: "" is the repository root, else "dir/". */
	root_dir: string;
	/** Every blok.json in the repository, e.g. "gateway/blok.json". */
	blok_json_paths: string[];
	name: string;
	runtimes: string[];
	workflows: { total: number; http: number; cron: number; queue: number; mcp: number; code: number };
	crons: { id: string; schedule: string; timezone: string | null }[];
	migrations: number;
	/** blok.json `env` names; BLOK_PUBLIC_* ones are public. */
	env: string[];
	connections: { name: string; provider: string; optional: boolean; nodes: string[] }[];
	has_dockerfile: boolean;
	needs_db: boolean;
	suggested_tier: Plan;
	warnings: string[];
}

export interface NewProject {
	name: string;
	repo: string;
	branch: string;
	root_dir: string;
	plan: Plan;
	region: string;
	installation_id?: number;
	env: { key: string; kind: EnvKind; value: string }[];
	connections: Record<string, Record<string, string>>;
}

export interface PublicKey {
	kid: string;
	jwk: JsonWebKey;
}

export interface Api {
	signupOpen(): Promise<boolean>;
	signIn(email: string, password: string): Promise<void>;
	signUp(email: string, password: string): Promise<void>;
	/** Resumes a session from the stored refresh token. */
	restore(): Promise<boolean>;
	signOut(): void;
	/** Called when the session ends (a 401 the refresh cannot fix). */
	onSignedOut(fn: () => void): void;
	/** The RSA key secrets are sealed to before they leave the browser (envelope.ts). */
	publicKey(): Promise<PublicKey>;

	projects(): Promise<Project[]>;
	usageSummary(): Promise<UsageSummary>;
	project(id: string): Promise<Project>;
	usage(id: string): Promise<Usage>;
	wakes(id: string, limit: number): Promise<Wake[]>;
	deploys(id: string): Promise<DeploySummary[]>;
	deploy(id: string): Promise<Deploy>;
	deployLogs(id: string, after: number): Promise<BuildChunk>;
	redeploy(id: string, applyPending: boolean): Promise<{ deploy_id: string; n: number }>;
	rollback(id: string, deployN: number): Promise<{ deploy_id: string; n: number }>;
	runtimeLogs(id: string, q: { q: string; level: "all" | "warn"; after: string }): Promise<RuntimePage>;
	settings(id: string): Promise<Settings>;
	/** Secret values in it are sealed first (envelope.ts withSealedSecrets). */
	patchPending(id: string, patch: PendingPatch): Promise<void>;
	discardPending(id: string): Promise<void>;
	addDomain(id: string, host: string): Promise<Domain>;
	verifyDomain(id: string, host: string): Promise<Domain>;
	removeDomain(id: string, host: string): Promise<void>;
	deleteProject(id: string, confirmName: string): Promise<void>;

	githubStatus(): Promise<GitHubStatus>;
	/** Creates the GitHub App: posts the manifest form to GitHub (the page leaves). */
	connectGitHub(): Promise<void>;
	/** On /github/created: trades GitHub's code for the App, returns where to install it. */
	convertGitHub(code: string, state: string): Promise<{ app_slug: string; install_url: string }>;
	/** Opens GitHub's install page for the app. */
	installGitHub(installUrl: string): Promise<void>;
	repos(): Promise<Repo[]>;
	regions(): Promise<Region[]>;
	detect(body: { repo: string; ref: string; root_dir?: string; installation_id?: number }): Promise<Detected>;
	/** Secret values in it are sealed first (envelope.ts withSealedSecrets). */
	createProject(body: NewProject): Promise<{ project_id: string; deploy_id: string }>;
}

export class ApiError extends Error {
	constructor(
		readonly status: number,
		readonly code: string,
		message: string,
	) {
		super(message);
	}
}

interface Session {
	userId: string;
	token: string;
	expiresIn: number;
	refreshToken: string;
}

const REFRESH_KEY = "blokcloud.refresh";

export function createHttpApi(base = ""): Api {
	let access: string | null = null;
	let refreshing: Promise<boolean> | null = null;
	let signedOut = () => {};

	const keep = (s: Session) => {
		access = s.token;
		localStorage.setItem(REFRESH_KEY, s.refreshToken);
	};
	const drop = () => {
		access = null;
		localStorage.removeItem(REFRESH_KEY);
	};

	async function raw(method: string, path: string, body?: unknown, token?: string | null) {
		const headers: Record<string, string> = { accept: "application/json" };
		if (body !== undefined) headers["content-type"] = "application/json";
		if (token) headers.authorization = `Bearer ${token}`;
		return fetch(base + path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
	}

	async function parse<T>(res: Response): Promise<T> {
		const text = await res.text();
		const data = text ? JSON.parse(text) : {};
		if (!res.ok) throw new ApiError(res.status, data.error ?? "http_error", data.message ?? res.statusText);
		return data as T;
	}

	// The refresh token is single-use: one refresh in flight, shared by every caller.
	function refresh(): Promise<boolean> {
		refreshing ??= (async () => {
			const rt = localStorage.getItem(REFRESH_KEY);
			if (!rt) return false;
			const res = await raw("POST", "/auth/refresh", { refreshToken: rt });
			if (!res.ok) {
				drop();
				return false;
			}
			keep(await parse<Session>(res));
			return true;
		})().finally(() => {
			refreshing = null;
		});
		return refreshing;
	}

	async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
		let res = await raw(method, path, body, access);
		if (res.status === 401 && (await refresh())) res = await raw(method, path, body, access);
		if (res.status === 401) {
			drop();
			signedOut();
		}
		return parse<T>(res);
	}

	const get = <T>(path: string) => call<T>("GET", path);
	const post = <T>(path: string, body: unknown = {}) => call<T>("POST", path, body);
	const enc = encodeURIComponent;

	return {
		signupOpen: async () => (await parse<{ open: boolean }>(await raw("GET", "/auth/signup"))).open,
		signIn: async (email, password) => keep(await parse<Session>(await raw("POST", "/auth/login", { email, password }))),
		signUp: async (email, password) => keep(await parse<Session>(await raw("POST", "/auth/signup", { email, password }))),
		restore: refresh,
		signOut: () => {
			drop();
			signedOut();
		},
		onSignedOut: (fn) => {
			signedOut = fn;
		},

		publicKey: () => get("/v1/keys/public"),

		projects: async () => (await get<{ projects: Project[] }>("/v1/projects")).projects,
		usageSummary: () => get("/v1/usage/summary"),
		project: (id) => get(`/v1/projects/${enc(id)}`),
		usage: (id) => get(`/v1/projects/${enc(id)}/usage`),
		wakes: async (id, limit) => (await get<{ wakes: Wake[] }>(`/v1/projects/${enc(id)}/wakes?limit=${limit}`)).wakes,
		deploys: async (id) => (await get<{ deploys: DeploySummary[] }>(`/v1/projects/${enc(id)}/deploys`)).deploys,
		deploy: (id) => get(`/v1/deploys/${enc(id)}`),
		deployLogs: (id, after) => get(`/v1/deploys/${enc(id)}/logs?after=${after}`),
		redeploy: (id, applyPending) => post(`/v1/projects/${enc(id)}/deploys`, { apply_pending: applyPending }),
		rollback: (id, deployN) => post(`/v1/projects/${enc(id)}/rollback`, { deploy_n: deployN }),
		runtimeLogs: (id, { q, level, after }) =>
			get(`/v1/projects/${enc(id)}/logs?${new URLSearchParams({ q, level, after })}`),
		settings: (id) => get(`/v1/projects/${enc(id)}/settings`),
		patchPending: async (id, patch) => {
			await call("PATCH", `/v1/projects/${enc(id)}/pending`, patch);
		},
		discardPending: async (id) => {
			await call("DELETE", `/v1/projects/${enc(id)}/pending`);
		},
		addDomain: (id, host) => post(`/v1/projects/${enc(id)}/domains`, { host }),
		verifyDomain: (id, host) => post(`/v1/projects/${enc(id)}/domains/${enc(host)}/verify`),
		removeDomain: async (id, host) => {
			await call("DELETE", `/v1/projects/${enc(id)}/domains/${enc(host)}`);
		},
		deleteProject: async (id, confirmName) => {
			await call("DELETE", `/v1/projects/${enc(id)}`, { confirm_name: confirmName });
		},

		githubStatus: () => get("/v1/github/status"),
		connectGitHub: async () => {
			const { action, manifest } = await get<{ action: string; manifest: string }>("/v1/github/manifest");
			postForm(action, { manifest });
		},
		convertGitHub: (code, state) => post("/v1/github/convert", { code, state }),
		installGitHub: async (installUrl) => {
			window.location.assign(installUrl);
		},
		repos: async () => (await get<{ repos: Repo[] }>("/v1/github/repos")).repos,
		regions: async () => (await get<{ regions: Region[] }>("/v1/regions")).regions,
		detect: (body) => post("/v1/detect", body),
		createProject: (body) => post("/v1/projects", body),
	};
}

// GitHub's manifest flow takes a form POST, not a fetch.
function postForm(action: string, fields: Record<string, string>) {
	const form = document.createElement("form");
	form.method = "post";
	form.action = action;
	for (const [name, value] of Object.entries(fields)) {
		const input = document.createElement("input");
		input.type = "hidden";
		input.name = name;
		input.value = value;
		form.append(input);
	}
	document.body.append(form);
	form.submit();
}
