import type {
	AddTagResponse,
	ConfigResponse,
	DiffResponse,
	HealthResponse,
	MetricsResponse,
	RemoveTagResponse,
	RunDetail,
	RunEvent,
	RunListResponse,
	ScheduledDispatchesResponse,
	TagsResponse,
	Webhook,
	WebhooksResponse,
	WorkflowDetail,
	WorkflowStudioConfig,
	WorkflowStudioResponse,
	WorkflowSummary,
} from "@/types";

const BASE_URL = "/__blok";

async function fetchJson<T>(path: string, init?: RequestInit): Promise<T> {
	const res = await fetch(`${BASE_URL}${path}`, {
		...init,
		headers: {
			Accept: "application/json",
			...init?.headers,
		},
	});
	if (!res.ok) {
		const body = await res.json().catch(() => ({}));
		throw new ApiError(res.status, (body as { error?: string }).error || res.statusText);
	}
	return res.json() as Promise<T>;
}

export class ApiError extends Error {
	constructor(
		public status: number,
		message: string,
	) {
		super(message);
		this.name = "ApiError";
	}
}

// === Health & Config ===

export function fetchHealth(): Promise<HealthResponse> {
	return fetchJson("/health");
}

export function fetchConfig(): Promise<ConfigResponse> {
	return fetchJson("/config");
}

// === Workflows ===

export function fetchWorkflows(): Promise<WorkflowSummary[]> {
	return fetchJson("/workflows");
}

export function fetchWorkflowDetail(name: string): Promise<WorkflowDetail> {
	return fetchJson(`/workflows/${encodeURIComponent(name)}`);
}

export function fetchWorkflowStudio(name: string): Promise<WorkflowStudioResponse> {
	return fetchJson(`/workflows/${encodeURIComponent(name)}/studio`);
}

export function saveWorkflowStudio(
	name: string,
	config: WorkflowStudioConfig,
	baseEtag: string | null,
): Promise<WorkflowStudioResponse> {
	return fetchJson(`/workflows/${encodeURIComponent(name)}/studio`, {
		method: "PUT",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ config, baseEtag }),
	});
}

// Phase 5.2 — the runner's node catalog (`GET /__blok/nodes`): every
// resolvable node across module + runtime registries, with reflected schemas.
export interface NodeCatalogEntry {
	name: string;
	/** The resolvable `use` ref for a step (registry key or `runtime.<kind>:<name>`). */
	ref: string;
	description?: string;
	inputSchema?: unknown;
	outputSchema?: unknown;
	capabilityManifest?: {
		version: "1";
		classification: "agent-compatible" | "trusted-legacy" | "denied-to-agents";
		effects: string[];
		capabilities: string[];
		secrets: string[];
		determinism: string;
		idempotency: string;
		maturity: string;
		resources?: Record<string, number>;
	} | null;
	capabilityManifestStatus?: "declared" | "missing" | "invalid";
	capabilityManifestErrors?: string[];
	agentEligible?: boolean;
	agentEligibilityReason?: string;
	/** The family interface the node provides, e.g. `email/send@1` (ADR 0045). */
	implements?: string;
}

/** A BLOK 3 node contract as `GET /__blok/nodes` serves it. */
interface NodeContractJson {
	id: string;
	description?: string;
	input?: unknown;
	output?: unknown;
	implements?: string;
}

/** BLOK 3 serves the contracts themselves; the palette reads them as catalog entries. */
export function toCatalogEntry(node: NodeCatalogEntry | NodeContractJson): NodeCatalogEntry {
	if ("ref" in node && node.ref) return node;
	const contract = node as NodeContractJson;
	return {
		name: contract.id,
		ref: contract.id,
		description: contract.description,
		inputSchema: contract.input,
		outputSchema: contract.output,
		implements: contract.implements,
	};
}

export async function fetchNodeCatalog(): Promise<{ nodes: NodeCatalogEntry[]; count: number }> {
	const body = await fetchJson<{ nodes: Array<NodeCatalogEntry | NodeContractJson>; count?: number }>("/nodes");
	const nodes = body.nodes.map(toCatalogEntry);
	return { nodes, count: body.count ?? nodes.length };
}

// Phase 5.4 — the on-disk workflow definition with its etag, the authoring
// baseline for structural edits.
export interface WorkflowDefinitionResponse {
	definition: Record<string, unknown>;
	etag: string;
	sourcePath: string;
}

export function fetchWorkflowDefinition(name: string): Promise<WorkflowDefinitionResponse> {
	return fetchJson(`/workflows/${encodeURIComponent(name)}/definition`);
}

export function saveWorkflowDefinition(
	name: string,
	definition: Record<string, unknown>,
	baseEtag: string,
): Promise<WorkflowDefinitionResponse> {
	return fetchJson(`/workflows/${encodeURIComponent(name)}/definition`, {
		method: "PUT",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ definition, baseEtag }),
	});
}

/**
 * feat/studio-deploy-ux — the Deploy guard. Same route + body as
 * `saveWorkflowDefinition`, plus `dryRun: true`: the runner validates the
 * definition (normalizer — duplicate ids, malformed branch/forEach/etc.)
 * WITHOUT writing to disk. 200 `{valid:true, etag}` on success; a failing
 * dry run throws `ApiError` via `fetchJson` — 400 (`code: "invalid_definition"`)
 * or 409 (`code: "stale_etag"`, someone else changed the file) — callers
 * branch on `error.status`, mirroring the existing `saveStudio` 409 check.
 */
export interface DryRunValidationResponse {
	valid: true;
	etag: string;
}

export async function dryRunWorkflowDefinition(
	name: string,
	definition: Record<string, unknown>,
	baseEtag: string,
): Promise<DryRunValidationResponse> {
	const response = await fetchJson<DryRunValidationResponse>(`/workflows/${encodeURIComponent(name)}/definition`, {
		method: "PUT",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ definition, baseEtag, dryRun: true }),
	});
	// Version-skew guard: a runner that predates dryRun IGNORES the flag and
	// performs a REAL save, then answers with the save result — which has no
	// `valid` field. Treating that as "valid" would keep silently deploying
	// every draft edit ~500ms after it's made. Surface it loudly instead.
	if (response.valid !== true) {
		throw new DryRunUnsupportedError(
			"This runner is too old for draft validation (its response has no `valid` field) — the validation request was treated as a REAL save. Update the runner; canvas edits may have been deployed directly.",
		);
	}
	return response;
}

/** The connected runner predates dryRun support — see dryRunWorkflowDefinition. */
export class DryRunUnsupportedError extends Error {}

/**
 * #103 follow-up — operator escape hatch for the first-record-wins
 * semantic. Deleting the recorded sample lets the next successful run
 * re-record (assuming `recordSample: true` is still set on the trigger).
 * Resolves with `{deleted:true}` on success; the server returns `404`
 * when no recorded sample exists, which `fetchJson` raises as an
 * `ApiError(404, ...)` the caller can surface to the operator.
 */
export function deleteWorkflowSample(name: string): Promise<{ deleted: true }> {
	return fetchJson(`/workflows/${encodeURIComponent(name)}/sample`, { method: "DELETE" });
}

export function fetchWorkflowRuns(
	name: string,
	params?: { status?: string; limit?: number; offset?: number; sort?: string; env?: string },
): Promise<RunListResponse> {
	const query = new URLSearchParams();
	if (params?.status) query.set("status", params.status);
	if (params?.limit) query.set("limit", String(params.limit));
	if (params?.offset) query.set("offset", String(params.offset));
	if (params?.sort) query.set("sort", params.sort);
	if (params?.env) query.set("env", params.env);
	const qs = query.toString();
	return fetchJson(`/workflows/${encodeURIComponent(name)}/runs${qs ? `?${qs}` : ""}`);
}

// === Runs ===

export function fetchRuns(params?: {
	workflow?: string;
	status?: string;
	limit?: number;
	offset?: number;
	sort?: string;
	/**
	 * Phase 2.1 · environment scoping. When set, only runs whose
	 * `environment` matches are returned (legacy runs without the
	 * field default to `"production"`). Pass `"all"` or omit to
	 * disable scoping. Studio's hooks read `useEnvScope.current` and
	 * pass it here automatically.
	 */
	env?: string;
	/**
	 * Tier 2 quick-wins — filter by tags. AND semantics: all listed
	 * tags must be present on the run. Sent as `?tags=a,b,c`.
	 */
	tags?: string[];
	/**
	 * Filter by metadata. Accepts either:
	 *  - **`Record<string, string>`** (back-compat) — sent as
	 *    `?metadata.k1=v1&metadata.k2=v2`; equivalent to `op: "eq"` per key.
	 *  - **`MetadataFilterParam[]`** (F2, v0.5) — operator-aware filters.
	 *    Sent as `?metadata.<key>[__op]=<value>` with the operator as a
	 *    suffix. `in`/`nin` values are joined with commas; numeric
	 *    operators (`gt`/`lt`/`gte`/`lte`) accept any string the server
	 *    can coerce to a number.
	 *
	 * AND semantics across filters. Examples:
	 *   `[{key: "tier", op: "ne", value: "free"}]` → `?metadata.tier__ne=free`
	 *   `[{key: "region", op: "in", value: ["us", "eu"]}]` → `?metadata.region__in=us,eu`
	 */
	metadata?: Record<string, string> | MetadataFilterParam[];
}): Promise<RunListResponse> {
	const query = new URLSearchParams();
	if (params?.workflow) query.set("workflow", params.workflow);
	if (params?.status) query.set("status", params.status);
	if (params?.limit) query.set("limit", String(params.limit));
	if (params?.offset) query.set("offset", String(params.offset));
	if (params?.sort) query.set("sort", params.sort);
	if (params?.env) query.set("env", params.env);
	if (params?.tags && params.tags.length > 0) {
		query.set("tags", params.tags.join(","));
	}
	if (params?.metadata) {
		if (Array.isArray(params.metadata)) {
			for (const f of params.metadata) {
				const suffix = f.op === "eq" ? "" : `__${f.op}`;
				const value = Array.isArray(f.value) ? f.value.join(",") : f.value;
				query.set(`metadata.${f.key}${suffix}`, value);
			}
		} else {
			for (const [k, v] of Object.entries(params.metadata)) {
				query.set(`metadata.${k}`, v);
			}
		}
	}
	const qs = query.toString();
	return fetchJson(`/runs${qs ? `?${qs}` : ""}`);
}

/**
 * Studio-side shape of a single F2 metadata filter. Mirrors the
 * `MetadataFilter` type in `core/runner/src/tracing/types.ts` but with
 * a slightly looser typing — Studio doesn't import the runner's types
 * directly to keep the dep graph one-way.
 */
export interface MetadataFilterParam {
	key: string;
	op: "eq" | "ne" | "gt" | "gte" | "lt" | "lte" | "like" | "in" | "nin";
	value: string | string[];
}

export function fetchRunDetail(runId: string): Promise<RunDetail> {
	return fetchJson(`/runs/${encodeURIComponent(runId)}`);
}

export function fetchRunEvents(runId: string, since?: number): Promise<RunEvent[]> {
	const qs = since ? `?since=${since}` : "";
	return fetchJson(`/runs/${encodeURIComponent(runId)}/events${qs}`);
}

/**
 * Tier 2 · sub-workflow lineage. Returns runs that were started by a
 * `subworkflow:` step inside the given parent run, sorted oldest-first.
 * Returns `[]` when the run has no children.
 */
export function fetchSubRuns(runId: string): Promise<import("@/types").WorkflowRun[]> {
	return fetchJson(`/runs/${encodeURIComponent(runId)}/subruns`);
}

// === Logs (cross-run) ===
export interface LogsResponse {
	logs: Array<{
		id: string;
		runId: string;
		workflowName: string;
		workflowPath: string;
		nodeId?: string;
		nodeName?: string;
		level: "debug" | "info" | "warn" | "error";
		message: string;
		timestamp: number;
		data?: unknown;
	}>;
	total: number;
	truncated: boolean;
	query: { workflow?: string; level?: string; q?: string; since?: number; limit: number };
}

// === Queues (CLOUD-6) ===

/** Runs of a queue's consumer workflows over the last `rateWindowMs`, from the trace store. */
export interface QueueRate {
	processed: number;
	failed: number;
	perMinute: number;
}

/** One queue: what it holds now (queue model 2, ADR 0051) and what its triggers declare. */
export interface QueueSummary {
	queue: string;
	/** Pending and due. */
	ready: number;
	/** Pending, waiting for a delay or a retry's backoff. */
	delayed: number;
	/** Claimed by a consumer (in flight). */
	running: number;
	dead: number;
	/** ready + delayed. */
	depth: number;
	oldestReadyMs: number | null;
	/** Workflow ids whose queue trigger names this queue. */
	consumers: string[];
	deadLetter: boolean;
	maxAttempts: number | null;
	concurrency: number | null;
	/** null with no consumer or no trace store. */
	rate: QueueRate | null;
}

export interface QueuesResponse {
	queues: QueueSummary[];
	rateWindowMs: number;
	now: number;
}

/** Backend: `GET /__blok/api/queues` (blokctl queue ls). */
export function fetchQueues(): Promise<QueuesResponse> {
	return fetchJson("/api/queues");
}

/** A message that left its queue for good; payload and error come redacted. */
export interface DeadLetter {
	id: string;
	queue: string;
	reason: "failed" | "attempts_exhausted" | "expired";
	error: { code?: string; message?: string } | null;
	attempts: number;
	maxAttempts: number | null;
	priority: number;
	payload: unknown;
	createdAtMs: number;
	deadAtMs: number;
}

/** Backend: `GET /__blok/api/queues/:queue/dead?limit=N` (blokctl queue dead), newest first. */
export function fetchDeadLetters(queue: string, limit = 50): Promise<{ queue: string; dead: DeadLetter[]; limit: number }> {
	return fetchJson(`/api/queues/${encodeURIComponent(queue)}/dead?limit=${limit}`);
}

/**
 * Put dead letters back on their queue as new messages (attempts 0, due now), as
 * `blokctl queue retry`. Ids that are not dead letters of `queue` come back in `missing`.
 */
export function retryDeadLetters(
	queue: string,
	target: { ids: string[] } | { all: true },
): Promise<{ queue: string; retried: number; missing: string[] }> {
	return fetchJson(`/api/queues/${encodeURIComponent(queue)}/retry`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(target),
	});
}

// === Deployments (Phase 5) ===
export interface DeploymentSummary {
	workflowName: string;
	version: string;
	environment: string;
	runs: number;
	succeeded: number;
	failed: number;
	lastRunAt: number;
	firstRunAt: number;
	avgDurationMs: number;
	successRate: number;
}

export function fetchDeployments(params?: { env?: string; limit?: number }): Promise<{
	deployments: DeploymentSummary[];
	total: number;
	env: string | null;
}> {
	const query = new URLSearchParams();
	if (params?.env) query.set("env", params.env);
	if (params?.limit) query.set("limit", String(params.limit));
	const qs = query.toString();
	return fetchJson(`/deployments${qs ? `?${qs}` : ""}`);
}

export function fetchLogs(params?: {
	workflow?: string;
	level?: string;
	q?: string;
	since?: number;
	limit?: number;
	/** Phase 2.1 · environment scoping; see `fetchRuns` doc. */
	env?: string;
}): Promise<LogsResponse> {
	const query = new URLSearchParams();
	if (params?.workflow) query.set("workflow", params.workflow);
	if (params?.level) query.set("level", params.level);
	if (params?.q) query.set("q", params.q);
	if (params?.since !== undefined) query.set("since", String(params.since));
	if (params?.limit !== undefined) query.set("limit", String(params.limit));
	if (params?.env) query.set("env", params.env);
	const qs = query.toString();
	return fetchJson(`/logs${qs ? `?${qs}` : ""}`);
}

export function clearRuns(): Promise<{ deleted: number }> {
	return fetchJson("/runs", { method: "DELETE" });
}

export interface StartTestRunRequest {
	input?: Record<string, unknown>;
	mode?: "run" | "debug";
	breakpoints?: string[];
	/** false = "Run to here": skip the entry pause, pause only at breakpoints. */
	stopOnEntry?: boolean;
	artifactPolicy?: {
		screenshot?: "after-browser-action";
		trace?: "off";
	};
}

export interface StartTestRunResponse {
	runId: string;
	stream: string;
}

export function startTestRun(workflowName: string, request: StartTestRunRequest = {}): Promise<StartTestRunResponse> {
	return fetchJson(`/workflows/${encodeURIComponent(workflowName)}/test-runs`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(request),
	});
}

export type DebugControlAction = "continue" | "step" | "stop";

export function controlDebugRun(
	runId: string,
	action: DebugControlAction,
): Promise<{ runId: string; action: DebugControlAction; status: "running" | "cancelled" }> {
	return fetchJson(`/runs/${encodeURIComponent(runId)}/control`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ action }),
	});
}

// === Replay ===

export interface ReplayResponse {
	newRunId: string;
	originalRunId: string;
	workflowName: string;
	/**
	 * Tier 1 explicit replay lineage — same value as `originalRunId`,
	 * surfaced under the field name the new run's WorkflowRun will carry
	 * so callers don't need separate paths for "from response" vs
	 * "from a fetched run record".
	 */
	replayOf: string;
}

export function replayRun(
	runId: string,
	overrides?: { method?: string; path?: string; headers?: Record<string, string>; body?: unknown },
): Promise<ReplayResponse> {
	return fetchJson(`/runs/${encodeURIComponent(runId)}/replay`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: overrides ? JSON.stringify(overrides) : undefined,
	});
}

// === Cancellation ===

export interface CancelRunResponse {
	cancelled: boolean;
	runId: string;
	previousStatus: string;
	newStatus: "cancelled";
}

/**
 * Cancel a pending (delayed / debounced / queued) or running run.
 * Backend: `POST /__blok/runs/:runId/cancel`. The endpoint flips the
 * run's status to `"cancelled"` AND cancels the underlying scheduler
 * entry (`DeferredRunScheduler` / `DebounceCoordinator`) so the timer
 * doesn't fire later. Terminal states (completed / failed / expired /
 * crashed / timedOut) are non-cancellable — the endpoint returns 400.
 */
export function cancelRun(runId: string): Promise<CancelRunResponse> {
	return fetchJson(`/runs/${encodeURIComponent(runId)}/cancel`, {
		method: "POST",
	});
}

/**
 * Give up on a `stuck` or `failed` durable run (CLOUD-35), recording why.
 * Backend: `POST /__blok/api/runs/:runId/abandon {reason}`; 409 for any other status.
 */
export function abandonRun(runId: string, reason: string): Promise<{ run: string; status: "abandoned" }> {
	return fetchJson(`/api/runs/${encodeURIComponent(runId)}/abandon`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ reason }),
	});
}

// === Scheduled dispatches (E1) ===

/**
 * List pending scheduled dispatches — rows from `scheduled_dispatches`
 * that haven't fired yet. Powers Studio's "Scheduled" page so operators
 * can see + cancel inbound dispatches before they execute. Fired
 * runs are pruned from this table immediately; expired runs are pruned
 * by the Janitor. To see those, use the regular `/runs` view filtered
 * by `status=completed` / `status=expired` / etc.
 */
export function fetchScheduledDispatches(params?: {
	status?: string[];
	workflowName?: string;
	limit?: number;
	offset?: number;
}): Promise<ScheduledDispatchesResponse> {
	const query = new URLSearchParams();
	if (params?.status && params.status.length > 0) query.set("status", params.status.join(","));
	if (params?.workflowName) query.set("workflowName", params.workflowName);
	if (params?.limit) query.set("limit", String(params.limit));
	if (params?.offset) query.set("offset", String(params.offset));
	const qs = query.toString();
	return fetchJson(`/scheduled${qs ? `?${qs}` : ""}`);
}

// === Routing diagnostics (E4 follow-up) ===

/**
 * Mirror of `RoutingDiagnostic` from the runner. Surfaces boot-time
 * route-build problems (collisions, missing explicit paths, scan
 * errors) so Studio can render a banner on the Workflows page rather
 * than burying the issue in terminal logs.
 */
export interface RoutingDiagnostic {
	kind: "duplicate" | "any-shadows-specific" | "missing-path" | "scan-error";
	method?: string;
	path?: string;
	winnerSource?: string;
	droppedSource?: string;
	message: string;
	recordedAt: number;
}

export interface RoutingDiagnosticsResponse {
	diagnostics: RoutingDiagnostic[];
	count: number;
	now: number;
}

export function fetchRoutingDiagnostics(): Promise<RoutingDiagnosticsResponse> {
	return fetchJson("/routing");
}

// === Saved filters (E2) ===

export interface SavedFiltersResponse {
	filters: import("@/types").SavedFilter[];
}

export interface SaveFilterInput {
	name: string;
	status: string[];
	workflow: string[];
	triggerType: string[];
	runtimeKind: string[];
	node: string[];
	tags: string[];
	metadata: Record<string, string>;
	timePeriod: { type: "relative"; value: string } | { type: "absolute"; from: number; to: number } | null;
	durationBucket: string | null;
}

export function fetchSavedFilters(): Promise<SavedFiltersResponse> {
	return fetchJson("/saved-filters");
}

export function upsertSavedFilter(filter: SaveFilterInput): Promise<import("@/types").SavedFilter> {
	return fetchJson("/saved-filters", {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(filter),
	});
}

export function deleteSavedFilter(name: string): Promise<{ deleted: true }> {
	return fetchJson(`/saved-filters/${encodeURIComponent(name)}`, { method: "DELETE" });
}

// === Search ===

export interface SearchResponse {
	workflows: WorkflowSummary[];
	runs: import("@/types").WorkflowRun[];
}

export function searchTraces(query: string): Promise<SearchResponse> {
	return fetchJson(`/search?q=${encodeURIComponent(query)}`);
}

// === Diff ===

export function fetchRunDiff(runIdA: string, runIdB: string): Promise<DiffResponse> {
	return fetchJson(`/runs/diff?a=${encodeURIComponent(runIdA)}&b=${encodeURIComponent(runIdB)}`);
}

// === Tags ===

export function fetchTags(): Promise<TagsResponse> {
	return fetchJson("/tags");
}

export function addRunTags(runId: string, tags: string[]): Promise<AddTagResponse> {
	return fetchJson(`/runs/${encodeURIComponent(runId)}/tags`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify({ tags }),
	});
}

export function removeRunTag(runId: string, tag: string): Promise<RemoveTagResponse> {
	return fetchJson(`/runs/${encodeURIComponent(runId)}/tags/${encodeURIComponent(tag)}`, { method: "DELETE" });
}

// === Metrics ===

export function fetchMetrics(workflow?: string): Promise<MetricsResponse> {
	const qs = workflow ? `?workflow=${encodeURIComponent(workflow)}` : "";
	return fetchJson(`/metrics${qs}`);
}

// === Send Request (Request Builder) ===

export async function sendWorkflowRequest(opts: {
	method: string;
	path: string;
	headers?: Record<string, string>;
	body?: string;
}): Promise<{ status: number; headers: Record<string, string>; body: string }> {
	const res = await fetch(opts.path, {
		method: opts.method,
		headers: {
			"Content-Type": "application/json",
			...opts.headers,
		},
		body: opts.method !== "GET" && opts.method !== "HEAD" ? opts.body : undefined,
	});

	const responseHeaders: Record<string, string> = {};
	res.headers.forEach((value, key) => {
		responseHeaders[key] = value;
	});

	const text = await res.text();
	return { status: res.status, headers: responseHeaders, body: text };
}

// === Export ===

/**
 * Download an export file (JSON or CSV) by triggering a browser download.
 */
export function downloadExport(url: string, filename: string): void {
	const a = document.createElement("a");
	a.href = `${BASE_URL}${url}`;
	a.download = filename;
	a.style.display = "none";
	document.body.appendChild(a);
	a.click();
	document.body.removeChild(a);
}

export function exportRunJson(runId: string): void {
	downloadExport(`/runs/${encodeURIComponent(runId)}/export?format=json`, `blok-run-${runId}.json`);
}

export function exportRunCsv(runId: string): void {
	downloadExport(`/runs/${encodeURIComponent(runId)}/export?format=csv`, `blok-run-${runId}.csv`);
}

export function exportRunsJson(params?: { workflow?: string; status?: string }): void {
	const query = new URLSearchParams();
	query.set("format", "json");
	if (params?.workflow) query.set("workflow", params.workflow);
	if (params?.status) query.set("status", params.status);
	downloadExport(`/runs/export?${query.toString()}`, `blok-runs-${Date.now()}.json`);
}

export function exportRunsCsv(params?: { workflow?: string; status?: string }): void {
	const query = new URLSearchParams();
	query.set("format", "csv");
	if (params?.workflow) query.set("workflow", params.workflow);
	if (params?.status) query.set("status", params.status);
	downloadExport(`/runs/export?${query.toString()}`, `blok-runs-${Date.now()}.csv`);
}

// === Webhooks ===

export function fetchWebhooks(): Promise<WebhooksResponse> {
	return fetchJson("/webhooks");
}

export function createWebhook(opts: {
	url: string;
	events?: string[];
	secret?: string;
}): Promise<Webhook> {
	return fetchJson("/webhooks", {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(opts),
	});
}

export function deleteWebhook(id: string): Promise<{ removed: boolean }> {
	return fetchJson(`/webhooks/${encodeURIComponent(id)}`, { method: "DELETE" });
}

// === Custom Dashboards ===

export function fetchDashboards(): Promise<import("@/types").DashboardsResponse> {
	return fetchJson("/dashboards");
}

export function fetchDashboard(id: string): Promise<import("@/types").Dashboard> {
	return fetchJson(`/dashboards/${encodeURIComponent(id)}`);
}

export function createDashboard(data: {
	name: string;
	description?: string;
	widgets?: import("@/types").DashboardWidget[];
	isDefault?: boolean;
}): Promise<import("@/types").Dashboard> {
	return fetchJson("/dashboards", {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(data),
	});
}

export function updateDashboard(
	id: string,
	data: Partial<import("@/types").Dashboard>,
): Promise<import("@/types").Dashboard> {
	return fetchJson(`/dashboards/${encodeURIComponent(id)}`, {
		method: "PUT",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(data),
	});
}

export function deleteDashboard(id: string): Promise<{ deleted: boolean }> {
	return fetchJson(`/dashboards/${encodeURIComponent(id)}`, { method: "DELETE" });
}

export function duplicateDashboard(id: string): Promise<import("@/types").Dashboard> {
	return fetchJson(`/dashboards/${encodeURIComponent(id)}/duplicate`, {
		method: "POST",
	});
}

// === AI Error Explanation ===

export function explainRunError(runId: string, nodeId?: string): Promise<import("@/types").ExplainResponse> {
	return fetchJson(`/runs/${encodeURIComponent(runId)}/explain`, {
		method: "POST",
		headers: { "Content-Type": "application/json" },
		body: JSON.stringify(nodeId ? { nodeId } : {}),
	});
}

// === Concurrency observability (Tier 2 follow-up) ===

export interface ConcurrencyHealth {
	backend: string;
	disabled: boolean;
	leaseMs: number;
}

export interface ConcurrencyBucket {
	workflowName: string;
	concurrencyKey: string;
	inFlight: number;
	leases: Array<{ runId: string; expiresAt: number }>;
}

export interface ConcurrencyState {
	totalBuckets: number;
	totalLeases: number;
	buckets: ConcurrencyBucket[];
}

export function fetchConcurrencyHealth(): Promise<ConcurrencyHealth> {
	return fetchJson("/concurrency/health");
}

export function fetchConcurrencyState(): Promise<ConcurrencyState> {
	return fetchJson("/concurrency/state");
}

/** One upstream of an edge route: answering a connection now, or resting after a refusal. */
export interface EdgeUpstream {
	address: string;
	reachable: boolean;
	resting: boolean;
}

export interface EdgeRoute {
	hosts: string[];
	upstreams: EdgeUpstream[];
	static: string | null;
	maxRequestBody: number | null;
}

export interface EdgeCertificate {
	file: string;
	hosts: string[];
	notAfter: string | null;
	daysLeft: number | null;
	expiresSoon: boolean;
}

/** `/__blok/api/edge`: the edge `blokctl serve` runs in front of the app (`blok.json` "edge"). */
export interface EdgeStatus {
	enabled: boolean;
	message?: string;
	mode?: "serve" | "edge";
	config?: string | null;
	loadedAt?: string;
	lastError?: { at: string; message: string } | null;
	listen?: { https: string | null; http: string | null; admin: string | null };
	routes?: EdgeRoute[];
	certificates?: EdgeCertificate[];
	uncoveredHosts?: string[];
	acme?: { email: string; directory: string; running: boolean; message: string | null } | null;
}

export function fetchEdge(): Promise<EdgeStatus> {
	return fetchJson<EdgeStatus>("/api/edge");
}
