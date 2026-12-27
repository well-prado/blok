/** What `/__blok/api/v1` answers, as far as the screens read it. A field is only ever added. */

export interface About {
	api: number;
	blok: string;
	/** The app's name in blok.json; an older app does not say it. */
	app?: string;
	signIn: boolean;
	signedIn?: boolean;
	/** Who is in: null in `dev`, where nobody signs in. */
	who?: { name: string; keyId: string | null; expiresAtMs: number | null; expiresInMs?: number | null } | null;
	/** The panel this Studio is inside of: it gives the ticket that signs in, and the next one. */
	ticketsFrom?: string | null;
	/** What the Studio inside a panel has of the app besides its database. */
	shows?: { connections: boolean; panels: boolean } | null;
	can?: Partial<Record<"see" | "operate" | "edit" | "build" | "publish" | "seeValues" | "seeTables" | "keys" | "test" | "try" | "ask", boolean>>;
	keeps?: { history: boolean; stepOutputs: string; stepValues: string };
}

export type RunStatus =
	| "running"
	| "waiting"
	| "retrying"
	| "queued"
	| "unwinding"
	| "stuck"
	| "completed"
	| "failed"
	| "compensated"
	| "cancelled"
	| "abandoned"
	| "stopped";

export type StepState = "succeeded" | "failed" | "running" | "waiting" | "interrupted" | "not_run";

/** A value, or that the app kept none and why. */
export interface Kept {
	kept: boolean;
	value?: unknown;
	why?: string;
	hidden?: boolean;
}

export interface RunRow {
	id: string;
	workflow: string;
	status: RunStatus;
	durable: boolean;
	number: number | null;
	startedAtMs: number;
	endedAtMs: number | null;
	durationMs: number | null;
	error: string | null;
	errorCode: string | null;
	startedBy: string | null;
	subject?: string | null;
	tags?: Record<string, string>;
	attempt?: number;
	waitingUntilMs?: number | null;
	retryAtMs?: number | null;
	path?: { path: string; state: StepState }[];
}

/** What a schedule ran, joined: its newest run, and how many there were. */
export interface ScheduleRuns {
	run: RunRow;
	window: "hour" | "day";
	times: number;
	failed: number;
}

export interface RunPage {
	runs: RunRow[];
	next: string | null;
}

export interface RunStep {
	path: string;
	kind: "step" | "wait" | "undo";
	node?: string;
	state: StepState;
	off?: boolean;
	startedAtMs?: number;
	durationMs?: number;
	attempts: number;
	error?: string;
	message?: string;
	caught?: boolean;
	given?: "pinned" | "earlier" | "skipped";
	input: Kept;
	output: Kept;
	untilMs?: number;
	event?: string;
	undo?: "running" | "done" | "failed";
	childRunId?: string;
}

export interface Run {
	id: string;
	workflow: string;
	status: RunStatus;
	durable: boolean;
	number?: number | null;
	startedAtMs: number;
	endedAtMs: number | null;
	durationMs: number | null;
	error: string | null;
	message?: string | null;
	attempt?: number;
	retryAtMs?: number | null;
	waitingUntilMs?: number | null;
	parentRunId?: string | null;
	retryOf?: string | null;
	traceId?: string | null;
	startedBy?: string | null;
	subject?: string | null;
	tags?: Record<string, string> | null;
	input: Kept;
	output: Kept;
}

export interface RunDetail {
	run: Run;
	workflow: Definition | null;
	workflowFrom: "run" | "now";
	workflowIsCurrent: boolean | null;
	steps: RunStep[];
	moreSteps: boolean;
}

export interface TriggerView {
	kind: string;
	of: unknown;
}

export interface WorkflowInfo {
	id: string;
	name: string;
	description: string | null;
	version: string | null;
	triggers: TriggerView[];
	file?: string;
	language?: "json" | "rust" | "typescript";
	hash?: string;
	editable?: boolean;
	paused?: { by: string | null; reason: string | null; sinceMs: number };
	/** Nobody saved it yet: it is only a draft of the Studio. */
	draft?: boolean;
	/** What was saved of it in the repository and is not deployed yet. */
	waits?: "new" | "changed" | "gone";
	/** Its blocks as letters; an older app does not say it. */
	shape?: string;
}

/** A block, with the blocks inside it. */
export interface EntryView {
	/** Its JSON pointer in the definition: its name on the canvas. */
	at: string;
	kind: "step" | "wait" | "fail" | "conditions" | "parallel" | "transaction";
	path?: string;
	node?: string;
	calls?: string;
	off?: boolean;
	lines?: { first: number; last: number };
	fromAccessRule?: boolean;
	branches?: { at: string; if?: string; entries: EntryView[] }[];
	entries?: EntryView[];
	onError?: EntryView[];
	undo?: EntryView[];
}

export interface WorkflowLink {
	kind: "call" | "start" | "queue" | "stream" | "channel" | "lines" | "frames" | "refused" | "runs";
	from: string;
	at?: string;
	through?: string;
	to: string | null;
	why?: string;
}

export interface Definition {
	name: string;
	trigger: Record<string, unknown>;
	steps: unknown[];
	[field: string]: unknown;
}

export interface WorkflowDetail {
	workflow: WorkflowInfo;
	definition: Definition;
	entries: EntryView[];
	links: WorkflowLink[];
}

export interface WorkflowMap {
	workflows: WorkflowInfo[];
	links: WorkflowLink[];
}

export interface ComparedStep {
	path: string;
	node?: string;
	a: { state: StepState; durationMs?: number; attempts: number; error?: string } | null;
	b: { state: StepState; durationMs?: number; attempts: number; error?: string } | null;
	sameOutput: boolean | null;
	same: boolean;
}

export interface Compared {
	a: Run;
	b: Run;
	sameWorkflow: boolean;
	sameVersion: boolean | null;
	sameInput: boolean | null;
	partsAt: string | null;
	steps: ComparedStep[];
}

export interface TraceSpanRow {
	recordedAtMs: number;
	span: { id: string; key: string; kind: string; ms: number; ok: boolean; path?: string; parent?: string; attempts?: number };
}

/** A field's shape, as far as the screens say it in a word. */
export interface Schema {
	type?: string | string[];
	format?: string;
	enum?: unknown[];
	const?: unknown;
	items?: Schema;
	anyOf?: Schema[];
	oneOf?: Schema[];
	properties?: Record<string, Schema>;
	required?: string[];
	description?: string;
	$ref?: string;
}

export interface NodeRow {
	id: string;
	title: string;
	family: string;
	icon: string | null;
	description: string;
	source: { kind: "project" | "builtin" | "block" | "catalog"; name?: string; version?: string };
	connections: { handle: string; provider: string; optional: boolean; connected: boolean | null }[];
	effects: string[];
	uses: number;
	/** The command that adds it, when the app does not have it. */
	add?: string;
	category?: string | null;
}

export interface NodePage {
	nodes: NodeRow[];
	total: number;
	catalog: "loading" | "ready" | "unreachable" | "off";
}

export interface Checked {
	ok: boolean;
	stale: boolean;
	atMs?: number;
	failed?: string[];
}

export interface NodeContract {
	input: Schema;
	output: Schema;
	errors?: string[];
	errorMeanings?: Record<string, string>;
	retryable?: string[];
	retries?: number;
	timeoutMs?: number;
	properties?: { name: string; holds: string }[];
	proof?: { theorems: string[] };
}

export interface NodeDetail extends NodeRow {
	contract: NodeContract;
	/** A step that calls it wants an undo. */
	leavesAChange: boolean;
	/** `undo` names the nodes that take the step back. */
	usedBy: { workflow: string; at: string; step: string; undo?: string[] }[];
	facts?: {
		file?: string;
		handler?: string;
		from?: { kind: string; name?: string; version?: string };
		tests: { file?: string; cases: string[]; last?: Checked | null } | null;
		proved?: Checked;
	} | null;
}

export interface TestsKnown {
	files: { id: string; last?: Checked | null }[];
}

export interface TestRun {
	id: string;
	state: "running" | "passed" | "failed" | "error" | "cancelled";
	passed: number;
	failed: number;
	total?: number | null;
	/** What the terminal would print, line by line; the last one says why it could not run. */
	events?: { event: string; message?: string; case?: { name: string; ok: boolean; message?: string; ms?: number } }[];
}
